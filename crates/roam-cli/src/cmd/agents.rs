//! Agent CLIs: `statusline`, `agent-hook` (both hot paths) and `resume`.

use crate::args::Args;
use crate::glyphs;
use crate::link::SocketLink;
use crate::util::{self, Result, now, tilde};
use roam_agents::claude::{hooks, statusline as line};
use roam_core::Layout;
use roam_profiles::Registry;
use std::io::IsTerminal;
use std::io::Write;
use std::path::Path;

/// `roam statusline`: Claude Code's JSON on stdin, one short string out.
pub fn statusline() -> Result<i32> {
    let stdin = util::read_stdin();
    let Ok(layout) = Layout::from_env() else {
        return Ok(0);
    };
    let Some(dir) = line::directory(&stdin) else {
        return Ok(0);
    };
    let answer = SocketLink::new(&layout)
        .query(&dir)
        .map(|(summary, _)| summary);
    let text = crate::link::status_text(answer.as_ref(), now(), || {
        layout.sync_root(&dir).ok().flatten().is_some()
    });
    print!("{}", crate::glyphs::pretty(&text));
    let _ = std::io::stdout().flush();
    Ok(0)
}

/// `roam agent-hook <agent> <event>`: fails open, always.
pub fn agent_hook(mut args: Args) -> Result<i32> {
    let agent = args.next().unwrap_or_default();
    let event = args.next().unwrap_or_default();
    if agent != roam_agents::claude::AGENT {
        // No hooks for other agents yet: let them through.
        return Ok(0);
    }
    let stdin = util::read_stdin();
    let Ok(layout) = Layout::from_env() else {
        return Ok(0);
    };
    let link = SocketLink::new(&layout);
    let sleep = |d| std::thread::sleep(d);
    let env = hooks::HookEnv {
        time: &util::when,
        sleep: &sleep,
        max_wait: hooks::DEFAULT_MAX_WAIT,
        poll: hooks::DEFAULT_POLL,
    };
    let out = hooks::handle(&event, &stdin, &link, &env);
    print!("{}", crate::glyphs::pretty(&out.stdout));
    let _ = std::io::stdout().flush();
    Ok(out.exit_code)
}

/// Which machine last wrote a transcript: asked of the daemon, or of
/// Syncthing directly when the daemon is not running.
enum MachineOf {
    Daemon {
        client: std::cell::RefCell<roam_daemon::client::Client>,
        me: Option<String>,
    },
    Direct(Direct),
}

/// Syncthing's own file info, for when there is no daemon.
struct Direct {
    syncthing: Option<roam_syncthing::Syncthing>,
    /// (folder path, folder id)
    folders: Vec<(std::path::PathBuf, String)>,
    /// (device id, machine name)
    devices: Vec<(String, String)>,
}

impl MachineOf {
    fn new(layout: &Layout) -> MachineOf {
        if let Ok(client) = roam_daemon::client::Client::connect(layout) {
            return MachineOf::Daemon {
                client: std::cell::RefCell::new(client),
                me: layout.machine_name().ok().flatten(),
            };
        }
        use roam_core::transport::Transport;
        let syncthing = roam_syncthing::Syncthing::discover().ok();
        let folders = syncthing
            .as_ref()
            .and_then(|s| s.folders().ok())
            .map(|folders| folders.into_iter().map(|f| (f.path, f.id)).collect())
            .unwrap_or_default();
        let devices = layout
            .load_control()
            .map(|c| {
                c.machines
                    .into_iter()
                    .map(|(name, entry)| (entry.syncthing, name))
                    .collect()
            })
            .unwrap_or_default();
        MachineOf::Direct(Direct {
            syncthing,
            folders,
            devices,
        })
    }

    fn get(&self, path: &Path) -> Option<String> {
        match self {
            MachineOf::Daemon { client, me } => {
                let info = client.borrow_mut().file_info(path).ok()?.info?;
                if info.this_machine {
                    me.clone()
                } else {
                    info.machine
                }
            }
            MachineOf::Direct(direct) => direct.get(path),
        }
    }
}

impl Direct {
    fn get(&self, path: &Path) -> Option<String> {
        use roam_core::transport::Transport;
        let syncthing = self.syncthing.as_ref()?;
        let (root, id) = self
            .folders
            .iter()
            .filter(|(root, _)| path.starts_with(root))
            .max_by_key(|(root, _)| root.components().count())?;
        let rel = path.strip_prefix(root).ok()?.to_str()?;
        let info = syncthing.file_info(id, rel).ok()??;
        // `modifiedBy` is the short form of a device ID: its first block.
        self.devices
            .iter()
            .find(|(device, _)| {
                !info.modified_by.is_empty() && device.starts_with(&info.modified_by)
            })
            .map(|(_, name)| name.clone())
    }
}

/// Where a session ran, for the list: `acme/api`.
fn place(cwd: Option<&Path>, layout: &Layout) -> String {
    let Some(cwd) = cwd else {
        return "?".to_string();
    };
    match layout.sync_root(cwd).ok().flatten() {
        Some(root) => {
            let name = root.name();
            match cwd.strip_prefix(&root.root) {
                Ok(rel) if !rel.as_os_str().is_empty() => format!("{name}/{}", rel.display()),
                _ => name,
            }
        }
        None => tilde(cwd, &layout.home),
    }
}

/// `roam resume [id] [--agent A] [-n N]`.
pub fn resume(mut args: Args) -> Result {
    let agent = args.value("--agent")?;
    let limit = match args.value("-n")? {
        Some(n) => n
            .parse::<usize>()
            .map_err(|_| util::usage(format!("-n {n}: not a number")))?,
        None => 15,
    };
    let selector = args.next();
    args.finish()?;
    let layout = util::layout()?;
    let registry = Registry::load(&layout)?;
    let mut warnings = Vec::new();
    let roots = roam_agents::known_context_roots(&layout)?;
    let profiles = roam_agents::discover(&layout, &registry, &roots, &mut warnings)?;
    let machine_of = MachineOf::new(&layout);
    let options = roam_agents::ListOptions {
        // An id may be any session; the list shows the newest.
        limit: selector.is_none().then_some(limit),
        agent,
    };
    let index = roam_agents::list_sessions(&layout, &registry, &profiles, &options, &|path| {
        machine_of.get(path)
    })?;
    warnings.extend(index.warnings.iter().cloned());
    for warning in &warnings {
        esay!("⚠ {warning}");
    }
    if index.sessions.is_empty() {
        say!("no agent sessions found");
        return Ok(());
    }
    let session = match &selector {
        Some(selector) => roam_agents::select(&index.sessions, selector)?,
        None => {
            let me = layout
                .machine_name()
                .ok()
                .flatten()
                .unwrap_or_else(|| "here".to_string());
            let rows: Vec<Row> = index
                .sessions
                .iter()
                .map(|s| Row {
                    agent: s.agent.clone(),
                    folder: truncate_middle(&place(s.cwd.as_deref(), &layout), PLACE_WIDTH),
                    title: s
                        .title
                        .as_deref()
                        .map(|t| truncate(t, 40))
                        .unwrap_or_default(),
                    // Not in a synced folder: written here.
                    machine: s.machine.clone().unwrap_or_else(|| me.clone()),
                    when: util::when(s.last_activity),
                })
                .collect();
            for line in session_list(&rows) {
                say!("{line}");
            }
            // Without a terminal nobody can answer: list, don't pick. Found
            // on a real machine: a script running `roam resume` resumed the
            // newest session by itself.
            if !std::io::stdin().is_terminal() {
                say!("roam resume <n> or <id> resumes one");
                return Ok(());
            }
            say!(
                "{}",
                crate::style::dim(
                    "roam resume <id> skips this list · --agent codex lists one agent"
                )
            );
            let answer = util::ask("resume which?", "1", false);
            roam_agents::select(&index.sessions, &answer)?
        }
    };
    let plan = roam_agents::plan(session, &layout, &registry)?;
    for warning in &plan.warnings {
        esay!("⚠ {warning}");
    }
    say!("→ {} in {}", plan.display(), tilde(&plan.cwd, &layout.home));
    let mut command = std::process::Command::new(&plan.program);
    command.args(&plan.args).current_dir(&plan.cwd);
    for name in &plan.unset {
        command.env_remove(name);
    }
    command.envs(&plan.env);
    Err(util::exec(command, &plan.program))
}

/// One session in `roam resume`'s list.
struct Row {
    agent: String,
    folder: String,
    title: String,
    machine: String,
    when: String,
}

/// The list, with a header and the columns lined up.
fn session_list(rows: &[Row]) -> Vec<String> {
    let header = Row {
        agent: "agent".into(),
        folder: "folder".into(),
        title: "title".into(),
        machine: "on".into(),
        when: "last active".into(),
    };
    let cells = |r: &Row| {
        [
            r.agent.clone(),
            r.folder.clone(),
            r.title.clone(),
            r.machine.clone(),
            r.when.clone(),
        ]
    };
    let all: Vec<[String; 5]> = std::iter::once(&header).chain(rows).map(cells).collect();
    let widths: Vec<usize> = (0..5)
        .map(|c| all.iter().map(|r| glyphs::width(&r[c])).max().unwrap_or(0))
        .collect();
    let number = rows.len().to_string().len();
    all.iter()
        .enumerate()
        .map(|(i, row)| {
            let n = if i == 0 { String::new() } else { i.to_string() };
            let mut line = format!("{n:<number$}");
            for (cell, width) in row.iter().zip(&widths) {
                line.push_str("  ");
                line.push_str(&glyphs::pad(cell, *width));
            }
            line.trim_end().to_string()
        })
        .collect()
}

/// The widest folder in `roam resume`'s list: one long path (the Claude
/// desktop app's scratch folders run past 140 characters) widened every row.
const PLACE_WIDTH: usize = 40;

/// Keep both ends of a path, the end (which folder) more than the start
/// (where it is).
fn truncate_middle(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let head = (max - 1) / 3;
    let tail = max - 1 - head;
    let start: String = text.chars().take(head).collect();
    let end: String = text.chars().skip(count - tail).collect();
    format!("{start}…{end}")
}

fn truncate(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max - 1).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_list_has_headers_and_lines_up() {
        let row = |agent: &str, folder: &str, title: &str, machine: &str, when: &str| Row {
            agent: agent.into(),
            folder: folder.into(),
            title: title.into(),
            machine: machine.into(),
            when: when.into(),
        };
        let lines = session_list(&[
            row(
                "claude",
                "~/Sources/roam",
                "Real machine test guide",
                "laptop",
                "16:53",
            ),
            row("codex", "acme/infra", "", "mini", "yesterday 16:19"),
        ]);
        assert_eq!(
            lines,
            [
                "   agent   folder          title                    on      last active",
                "1  claude  ~/Sources/roam  Real machine test guide  laptop  16:53",
                "2  codex   acme/infra                               mini    yesterday 16:19",
            ]
        );
    }

    #[test]
    fn long_places_keep_both_ends() {
        assert_eq!(truncate_middle("roam-trial/api", 40), "roam-trial/api");
        let long = "~/Library/Application Support/Claude/scratch-workspaces/c35ba42d-a53f/scratch-2026-11-18-df23cb";
        let short = truncate_middle(long, 40);
        assert_eq!(short.chars().count(), 40);
        assert!(short.starts_with("~/Library/App"), "{short}");
        assert!(short.ends_with("scratch-2026-11-18-df23cb"), "{short}");
        assert!(short.contains('…'));
        assert_eq!(truncate_middle("abcdef", 5), "a…def");
    }
}

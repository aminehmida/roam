//! Sync state: `status`, `ls`, `log`, `handoff`.

use crate::args::Args;
use crate::glyphs;
use crate::util::{self, Result, client_fail, fail, plural, tilde, usage, when};
use roam_core::{Context, Layout};
use roam_daemon::api::{
    ContextInfo, GitWaitingReport, HandoffSummary, PeerSync, RootKind, RootStatus, StatusReport,
    ToolInfo,
};
use roam_daemon::eventlog::EventLog;
use std::path::Path;
use std::time::Duration;

/// Columns laid out in terminal columns. The cells take their emoji here,
/// before they are measured: an emoji is two columns wide.
fn table(rows: &[Vec<String>]) -> Vec<String> {
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| row.iter().map(|cell| glyphs::pretty(cell)).collect())
        .collect();
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|c| {
            rows.iter()
                .filter_map(|r| r.get(c))
                .map(|t| glyphs::width(t))
                .max()
                .unwrap_or(0)
        })
        .collect();
    rows.iter()
        .map(|row| {
            let mut line = String::new();
            for (c, cell) in row.iter().enumerate() {
                if c + 1 == row.len() {
                    line.push_str(cell);
                } else {
                    line.push_str(&glyphs::pad(cell, widths[c] + 3));
                }
            }
            line.trim_end().to_string()
        })
        .collect()
}

/// A peer's cell in the all-folders table.
fn peer_cell(state: &PeerSync) -> String {
    match state {
        PeerSync::InSync { .. } => "✓ in sync".to_string(),
        PeerSync::Receiving { files } => format!("⇣ receiving {}", plural(*files, "file")),
        PeerSync::Sending { files } => format!("⇡ sending {}", plural(*files, "file")),
        PeerSync::Checking => "⟳ checking".to_string(),
        PeerSync::OfflineClean { at } => format!("✓ handed off at {}", when(*at)),
        PeerSync::OfflineNoHandoff { at: Some(at) } => {
            format!("⚠ offline since {} without a handoff", when(*at))
        }
        PeerSync::OfflineNoHandoff { at: None } => "⚠ offline without a handoff".to_string(),
    }
}

/// What `roam status` shows while the daemon has not worked out the
/// folders or heard from the transport yet.
const UNKNOWN_YET: &str =
    "sync state unknown yet: the daemon is starting or Syncthing hasn't answered";

/// The transport has reported on this folder: its peers and counts mean
/// something. Before that, an empty peer list says nothing about sharing.
fn root_known(report: &StatusReport, root: &RootStatus) -> bool {
    report.known && root.known
}

/// A waiting repository as `roam status` names it: its path in the folder
/// (`api`, `services/api`), the folder's name when it is the folder.
fn repo_name(root: &RootStatus, waiting: &GitWaitingReport) -> String {
    match waiting.repo.strip_prefix(&root.path) {
        Ok(rel) if rel.as_os_str().is_empty() => root.name.clone(),
        Ok(rel) => rel.display().to_string(),
        Err(_) => waiting
            .repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| waiting.repo.display().to_string()),
    }
}

/// The machines the objects can come from: those online, else every
/// machine the folder is shared with.
fn git_sources(root: &RootStatus) -> Vec<String> {
    let online: Vec<String> = root
        .peers
        .iter()
        .filter(|p| p.connected)
        .map(|p| p.machine.clone())
        .collect();
    if !online.is_empty() {
        return online;
    }
    if !root.machines.is_empty() {
        return root.machines.clone();
    }
    root.peers.iter().map(|p| p.machine.clone()).collect()
}

/// A repository whose arrived refs name commits not here yet: receiving
/// while the daemon still waits for them.
fn git_receiving(root: &RootStatus) -> Vec<String> {
    let from = match git_sources(root) {
        sources if sources.is_empty() => "another machine".to_string(),
        sources => sources.join(", "),
    };
    root.git_waiting
        .iter()
        .filter(|w| !w.given_up)
        .map(|w| {
            format!(
                "⇣ {}: waiting for git objects from {from}",
                repo_name(root, w)
            )
        })
        .collect()
}

/// The same once the daemon gave up waiting: the commits are on a
/// machine that went away before sending them.
fn git_given_up(root: &RootStatus) -> Vec<String> {
    let open = match git_sources(root).as_slice() {
        [one] => one.clone(),
        _ => "the other machine".to_string(),
    };
    root.git_waiting
        .iter()
        .filter(|w| w.given_up)
        .map(|w| {
            let verb = if w.refs.len() == 1 { "points" } else { "point" };
            // At most five names: a repository can have hundreds of refs.
            let refs = match w.refs.len() {
                0 => "a branch".to_string(),
                n if n <= 6 => w.refs.join(", "),
                n => format!("{} and {} more", w.refs[..5].join(", "), n - 5),
            };
            format!(
                "⚠ {}: {refs} {verb} at commits that never arrived; open {open}",
                repo_name(root, w)
            )
        })
        .collect()
}

fn own_cell(report: &StatusReport, root: &RootStatus) -> String {
    if root.skipped.is_some() {
        "⚠ not synced".to_string()
    } else if root.stopped.is_some() {
        "✗ stopped".to_string()
    } else if !root_known(report, root) {
        "? unknown yet".to_string()
    } else if root.waiting_first_sync {
        "… waiting for first sync".to_string()
    } else if root.need_items > 0 {
        format!("⇣ {} to receive", root.need_items)
    } else if root.git_waiting.iter().any(|w| !w.given_up) {
        "⇣ git objects".to_string()
    } else {
        "✓ up to date".to_string()
    }
}

fn header_lines(report: &StatusReport, out: &mut Vec<String>) {
    if !report.transport.ok {
        out.push(format!(
            "⚠ sync is not running: {}",
            report
                .transport
                .error
                .as_deref()
                .unwrap_or("Syncthing can't be reached")
        ));
    }
    if let Some(error) = &report.reconcile_error {
        out.push(format!("⚠ {error}"));
    }
}

fn footer_lines(report: &StatusReport, roots: &[&RootStatus], out: &mut Vec<String>) {
    for root in roots {
        if let Some(reason) = &root.skipped {
            out.push(format!("⚠ {}: not synced: {reason}", root.name));
        }
        if let Some(reason) = &root.stopped {
            out.push(format!(
                "✗ {}: Syncthing stopped syncing it: {reason}",
                root.name
            ));
        }
        out.extend(git_given_up(root));
    }
    if report.conflicts > 0 {
        let in_these: Vec<&str> = roots
            .iter()
            .filter(|r| r.conflicts > 0)
            .map(|r| r.name.as_str())
            .collect();
        let place = if in_these.is_empty() {
            String::new()
        } else {
            format!(" in {}", in_these.join(", "))
        };
        out.push(format!(
            "⚠ {}{place}: roam conflicts",
            plural(report.conflicts, "conflict")
        ));
    }
    for warning in &report.warnings {
        out.push(format!("⚠ {warning}"));
    }
}

/// `roam status`: this folder's state in a context, every folder outside.
pub fn status(args: Args) -> Result {
    args.finish()?;
    let layout = util::layout()?;
    let dir = util::cwd()?;
    let sync_root = layout.sync_root(&dir)?;
    let mut client = util::daemon(&layout)?;
    let report = client
        .status_fresh(sync_root.is_some().then_some(dir.as_path()))
        .map_err(client_fail)?;
    let lines = match &sync_root {
        Some(root) => folder_status(&report, &root.name(), &layout.home),
        None => {
            let control = layout.load_control().unwrap_or_default();
            let peers: Vec<String> = control
                .machines
                .keys()
                .filter(|m| **m != report.machine)
                .cloned()
                .collect();
            all_status(&report, &peers, &layout.home)
        }
    };
    for line in lines {
        say!("{line}");
    }
    Ok(())
}

/// `roam status` in a synced folder: which folder, where, shared with
/// whom, then one line per machine. `name`: the folder's name, for when
/// the daemon doesn't list it yet. Found on a real machine: from a
/// subfolder, nothing said which folder the lines were about.
fn folder_status(report: &StatusReport, name: &str, home: &Path) -> Vec<String> {
    let mut out = Vec::new();
    header_lines(report, &mut out);
    let roots: Vec<&RootStatus> = report.roots.iter().collect();
    if roots.is_empty() && !report.known {
        out.push(format!("? {name}: {UNKNOWN_YET}"));
    }
    for root in &roots {
        if root.kind == RootKind::LocalOnly {
            out.push(format!(
                "- {}: this machine only (roam share <machine>)",
                root.name
            ));
            continue;
        }
        if root.skipped.is_some() {
            continue;
        }
        if !root_known(report, root) {
            let with = if root.machines.is_empty() {
                String::new()
            } else {
                format!(" (shared with {})", root.machines.join(", "))
            };
            out.push(format!("? {}{with}: {UNKNOWN_YET}", root.name));
            // The daemon's own watch on git: known without the transport.
            out.extend(git_receiving(root));
            continue;
        }
        if root.waiting_first_sync {
            out.push(format!("… {}: waiting for the first sync", root.name));
        }
        if root.peers.is_empty() {
            out.push(format!("- {}: not shared with another machine", root.name));
            continue;
        }
        let machines: Vec<&str> = root.peers.iter().map(|p| p.machine.as_str()).collect();
        out.push(format!(
            "{}  {} · shared with {}",
            crate::style::bold(&root.name),
            tilde(&root.path, home),
            machines.join(", ")
        ));
        let start = out.len();
        if root.need_items > 0 && root.peers.iter().all(|p| !p.connected) {
            out.push(format!(
                "⚠ offline: {} still to receive for {}",
                plural(root.need_items, "file"),
                root.name
            ));
        }
        for peer in &root.peers {
            match peer.state {
                PeerSync::OfflineNoHandoff { .. } if peer.need_items > 0 => out.push(format!(
                    "⚠ offline: {} waiting for {}",
                    plural(peer.need_items, "file"),
                    peer.machine
                )),
                PeerSync::OfflineNoHandoff { .. } => {
                    out.push(peer.line.clone());
                    out.push("  Open it first, or carry on.".to_string());
                }
                _ => out.push(peer.line.clone()),
            }
        }
        out.extend(git_receiving(root));
        for line in &mut out[start..] {
            line.insert_str(0, "  ");
        }
    }
    footer_lines(report, &roots, &mut out);
    out
}

/// `roam status` outside a synced folder: folders × machines. `peers`:
/// the other machines of the control config, one column each.
fn all_status(report: &StatusReport, peers: &[String], home: &Path) -> Vec<String> {
    let mut out = Vec::new();
    header_lines(report, &mut out);
    let roots: Vec<&RootStatus> = report
        .roots
        .iter()
        .filter(|r| r.kind != RootKind::Control)
        .collect();
    if roots.is_empty() {
        if report.known {
            out.push(
                "no folders yet: roam init in a folder, then roam share <machine>".to_string(),
            );
        } else {
            out.push(format!("? {UNKNOWN_YET}"));
        }
        footer_lines(report, &roots, &mut out);
        return out;
    }
    if !report.known {
        out.push(format!("? {UNKNOWN_YET}"));
    }
    let mut rows = vec![{
        let mut header = vec!["folder".to_string(), format!("{} (here)", report.machine)];
        header.extend(peers.iter().cloned());
        header
    }];
    for root in &roots {
        let name = if root.kind == RootKind::DefaultProfile {
            tilde(&root.path, home)
        } else {
            root.name.clone()
        };
        let mut row = vec![name];
        if root.kind == RootKind::LocalOnly {
            row.push("✓ up to date".to_string());
            for (i, _) in peers.iter().enumerate() {
                row.push(if i + 1 == peers.len() {
                    "-  this machine only".to_string()
                } else {
                    "-".to_string()
                });
            }
            if peers.is_empty() {
                row.push("this machine only".to_string());
            }
        } else {
            let known = root_known(report, root);
            row.push(own_cell(report, root));
            for machine in peers {
                let shared = root.machines.contains(machine);
                row.push(match root.peers.iter().find(|p| &p.machine == machine) {
                    Some(peer) if known => peer_cell(&peer.state),
                    // Its state is not in yet; whether it shares the
                    // folder is (from the config).
                    _ if !known && (shared || root.machines.is_empty()) => "?".to_string(),
                    _ => "-".to_string(),
                });
            }
        }
        rows.push(row);
    }
    out.extend(table(&rows));
    footer_lines(report, &roots, &mut out);
    out
}

fn tools_of(ctx: &Context, layout: &Layout) -> Vec<ToolInfo> {
    ctx.config
        .tools
        .iter()
        .map(|(tool, decl)| ToolInfo {
            tool: tool.clone(),
            home: roam_profiles::resolve::decl_home(&ctx.root, ctx.kind, tool, decl, layout)
                .ok()
                .flatten(),
            profile: decl.profile.clone(),
        })
        .collect()
}

fn kind_of(ctx: &Context) -> String {
    match ctx.kind {
        roam_core::ContextKind::Repo => "repo",
        roam_core::ContextKind::Root => "root",
        roam_core::ContextKind::Workspace => "workspace",
    }
    .to_string()
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn local_ls(layout: &Layout) -> Result<Vec<ContextInfo>> {
    let mut out = Vec::new();
    let root = layout.root_context()?;
    out.push(ContextInfo {
        path: root.root.clone(),
        name: "~".to_string(),
        kind: Some("root".to_string()),
        present: true,
        sync_root: None,
        machines: root.config.machines.clone(),
        tools: tools_of(&root, layout),
        exclude: Vec::new(),
    });
    let entries = roam_reconcile::registry::entries(layout)?;
    for entry in &entries {
        let ctx = Context::load(&entry.path)?;
        let sync_root = entries
            .iter()
            .filter(|e| entry.path.starts_with(&e.path))
            .map(|e| e.path.clone())
            .min_by_key(|p| p.components().count());
        out.push(ContextInfo {
            path: entry.path.clone(),
            name: name_of(&entry.path),
            kind: ctx.as_ref().map(kind_of),
            present: ctx.is_some(),
            sync_root,
            machines: entry.machines.clone(),
            tools: ctx
                .as_ref()
                .map(|c| tools_of(c, layout))
                .unwrap_or_default(),
            exclude: ctx.map(|c| c.config.exclude).unwrap_or_default(),
        });
    }
    Ok(out)
}

/// Contexts on disk at or above `dir` that the list does not have: made
/// before `roam setup` named the machine, or by hand.
fn unregistered(layout: &Layout, dir: &Path, listed: &[ContextInfo]) -> Result<Vec<ContextInfo>> {
    let chain = layout.contexts_above(dir)?;
    let outermost = chain.last().map(|ctx| ctx.root.clone());
    Ok(chain
        .into_iter()
        .rev()
        .filter(|ctx| !listed.iter().any(|l| l.path == ctx.root))
        .map(|ctx| ContextInfo {
            name: name_of(&ctx.root),
            kind: Some(kind_of(&ctx)),
            present: true,
            sync_root: outermost.clone(),
            machines: ctx.config.machines.clone(),
            tools: tools_of(&ctx, layout),
            exclude: ctx.config.exclude.clone(),
            path: ctx.root,
        })
        .collect())
}

/// `roam ls`: every context, its profiles and machines. Asks the daemon,
/// or reads the registry itself when the daemon is not running. Contexts
/// above the current directory that are not registered are listed too.
pub fn ls(args: Args) -> Result {
    args.finish()?;
    let layout = util::layout()?;
    let contexts = match roam_daemon::client::Client::connect(&layout) {
        Ok(mut client) => client.ls().map_err(client_fail)?,
        Err(_) => local_ls(&layout)?,
    };
    let extra = unregistered(&layout, &util::cwd()?, &contexts)?;
    let me = layout.machine_name()?;
    let mut rows = vec![vec![
        "context".to_string(),
        "path".to_string(),
        "on".to_string(),
        "own profiles".to_string(),
        "kept on each machine".to_string(),
    ]];
    let all = contexts
        .iter()
        .map(|c| (c, true))
        .chain(extra.iter().map(|c| (c, false)));
    for (ctx, registered) in all {
        let root_name = ctx
            .sync_root
            .as_ref()
            .filter(|root| **root != ctx.path)
            .map(|root| {
                contexts
                    .iter()
                    .chain(&extra)
                    .find(|c| &c.path == root)
                    .map_or_else(|| tilde(root, &layout.home), |c| c.name.clone())
            });
        let is_root = ctx.kind.as_deref() == Some("root");
        let name = match (&root_name, is_root) {
            (Some(_), _) => format!("  {}", ctx.name),
            (None, true) => format!("{} (defaults)", ctx.name),
            (None, false) => ctx.name.clone(),
        };
        let on = if !registered {
            "not registered".to_string()
        } else if is_root {
            "every machine".to_string()
        } else if let Some(root) = &root_name {
            format!("with {root}")
        } else if ctx.machines.is_empty()
            || Some(&ctx.machines) == me.as_ref().map(|m| vec![m.clone()]).as_ref()
        {
            "this machine only".to_string()
        } else {
            ctx.machines.join(", ")
        };
        let mut path = tilde(&ctx.path, &layout.home);
        if !ctx.present {
            path.push_str(" (not on this machine)");
        }
        let tools: Vec<String> = ctx
            .tools
            .iter()
            .map(|t| match &t.profile {
                Some(profile) => format!("{} ({profile})", t.tool),
                None => t.tool.clone(),
            })
            .collect();
        let or_dash = |list: Vec<String>| {
            if list.is_empty() {
                "-".to_string()
            } else {
                list.join(", ")
            }
        };
        rows.push(vec![
            name,
            path,
            on,
            or_dash(tools),
            or_dash(ctx.exclude.clone()),
        ]);
    }
    for line in table(&rows) {
        say!("{line}");
    }
    if !extra.is_empty() {
        let fix = if me.is_some() {
            "roam init in each to register it"
        } else {
            "roam setup, then roam init in each"
        };
        say!("→ not registered: these don't sync and the daemon doesn't wire them ({fix})");
    }
    say!(
        "{}",
        crate::style::dim("roam which <tool> in a folder: which profile applies there, and why")
    );
    Ok(())
}

/// `roam log [-n N]`: this machine's event log, newest first.
pub fn log(mut args: Args) -> Result {
    let limit = match args.value("-n")? {
        Some(n) => n
            .parse()
            .map_err(|_| usage(format!("-n {n}: not a number")))?,
        None => 20,
    };
    args.finish()?;
    let layout = util::layout()?;
    let entries = EventLog::open(&layout).tail(limit)?;
    if entries.is_empty() {
        say!("nothing logged yet");
        return Ok(());
    }
    // Folder names for the IDs some entries carry, if the daemon is up.
    let folders = roam_daemon::client::Client::connect(&layout)
        .and_then(|mut c| c.status(None))
        .map(|report| {
            report
                .roots
                .into_iter()
                .filter_map(|r| {
                    let name = if r.kind == RootKind::Control {
                        "roam settings".to_string()
                    } else {
                        r.name
                    };
                    Some((r.id?, name))
                })
                .collect()
        })
        .unwrap_or_default();
    let names = super::logview::Names {
        folders,
        home: layout.home.display().to_string(),
    };
    let now = roam_daemon::Local::of(util::now());
    for line in super::logview::log_lines(&entries, now, &roam_daemon::Local::of, &names) {
        say!("{line}");
    }
    if entries.len() == limit {
        say!(
            "{}",
            crate::style::dim(&format!("older: roam log -n {}", limit * 5))
        );
    }
    Ok(())
}

/// `roam handoff [--timeout S]`: send everything now and wait for the
/// connected machines to confirm they have it.
pub fn handoff(mut args: Args) -> Result {
    let timeout = match args.value("--timeout")? {
        Some(s) => s
            .parse::<u64>()
            .map_err(|_| usage(format!("--timeout {s}: seconds expected")))?,
        None => 20,
    };
    args.finish()?;
    let layout = util::layout()?;
    let mut client = util::daemon(&layout)?;
    let summary = client
        .handoff(Duration::from_secs(timeout))
        .map_err(client_fail)?;
    let me = layout.machine_name()?;
    let others: Vec<String> = layout
        .load_control()
        .map(|c| {
            c.machines
                .into_keys()
                .filter(|m| Some(m) != me.as_ref())
                .collect()
        })
        .unwrap_or_default();
    let (lines, outcome) = handoff_report(&summary, timeout, &others);
    for line in lines {
        say!("{line}");
    }
    outcome.map_err(fail)
}

/// What `roam handoff` prints, and its error (empty: already said).
/// "Safe to close" needs the files and the handoff record on the peers:
/// without the record, a peer warns "disconnected without a handoff".
/// `others`: the other machines, to name the ones not connected.
fn handoff_report(
    summary: &HandoffSummary,
    timeout: u64,
    others: &[String],
) -> (Vec<String>, std::result::Result<(), String>) {
    let mut lines = Vec::new();
    let width = summary
        .sent
        .iter()
        .map(|s| glyphs::width(&s.folder))
        .max()
        .unwrap_or(0);
    for sent in &summary.sent {
        let mark = if summary.peers.contains(&sent.machine) {
            "✓"
        } else {
            "(not confirmed)"
        };
        lines.push(format!(
            "⇡ {}  {} → {} {mark}",
            glyphs::pad(&sent.folder, width),
            plural(sent.files, "file"),
            sent.machine
        ));
    }
    if summary.nobody {
        let who = match others {
            [] => String::new(),
            [one] => format!(" ({one} isn't connected)"),
            many => format!(" ({} aren't connected)", many.join(", ")),
        };
        lines.push(format!(
            "⚠ no other machine is online{who}, so nothing was confirmed"
        ));
        lines.push("  Changes leave as soon as one is back.".to_string());
        return (lines, Err(String::new()));
    }
    if !summary.scanning.is_empty() && summary.pending.is_empty() {
        lines.push(format!(
            "⚠ {} still scanning for changes, so nothing was confirmed",
            summary.scanning.join(", ")
        ));
        return (
            lines,
            Err(format!(
                "the scan took longer than {timeout}s: roam handoff --timeout {}",
                (timeout * 3).max(60)
            )),
        );
    }
    for (machine, files) in &summary.pending {
        lines.push(format!(
            "⚠ {machine} still needs {}",
            plural(*files, "file")
        ));
    }
    let who = summary.peers.join(" and ");
    let one = summary.peers.len() == 1;
    if summary.clean && summary.record_delivered {
        let verb = if one { "has" } else { "have" };
        lines.push(format!(
            "✓ {who} {verb} everything, safe to close ({}s)",
            summary.waited_secs
        ));
        (lines, Ok(()))
    } else if summary.pending.is_empty() && !summary.peers.is_empty() {
        let verb = if one { "has" } else { "have" };
        lines.push(format!(
            "⚠ {who} {verb} the files, but the handoff record did not arrive: {} may warn that this machine left without a handoff",
            if one { "it" } else { "they" }
        ));
        (
            lines,
            Err(format!(
                "the handoff record did not reach {who} within {timeout}s: roam handoff again, or keep this machine awake"
            )),
        )
    } else {
        (
            lines,
            Err(format!(
                "not everything arrived within {timeout}s: roam handoff again, or keep this machine awake"
            )),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn handoff(value: serde_json::Value) -> HandoffSummary {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn handoff_safe_only_when_the_record_arrived() {
        let base = json!({
            "clean": true, "nobody": false, "peers": ["desktop"], "pending": {},
            "sent": [{ "folder": "acme", "machine": "desktop", "files": 3 }],
            "waited_secs": 2, "record_delivered": true
        });
        let (lines, outcome) = handoff_report(&handoff(base.clone()), 20, &[]);
        assert_eq!(
            lines,
            [
                "⇡ acme  3 files → desktop ✓",
                "✓ desktop has everything, safe to close (2s)"
            ]
        );
        assert!(outcome.is_ok());

        // Files there, record not: no "safe to close", exit 1.
        let mut value = base.clone();
        value["clean"] = json!(false);
        value["record_delivered"] = json!(false);
        let (lines, outcome) = handoff_report(&handoff(value), 20, &[]);
        assert!(
            !lines.iter().any(|l| l.contains("safe to close")),
            "{lines:?}"
        );
        assert!(
            lines
                .last()
                .unwrap()
                .contains("the handoff record did not arrive"),
            "{lines:?}"
        );
        assert!(
            outcome
                .unwrap_err()
                .contains("handoff record did not reach desktop")
        );

        // Even a summary that says clean without the record is not safe.
        let mut value = base;
        value["record_delivered"] = json!(false);
        let (lines, outcome) = handoff_report(&handoff(value), 20, &[]);
        assert!(!lines.iter().any(|l| l.contains("safe to close")));
        assert!(outcome.is_err());
    }

    #[test]
    fn handoff_still_scanning() {
        let summary: HandoffSummary = serde_json::from_value(serde_json::json!({
            "clean": false, "nobody": false, "peers": [], "pending": {},
            "sent": [], "waited_secs": 20, "scanning": ["acme"]
        }))
        .unwrap();
        let (lines, result) = handoff_report(&summary, 20, &[]);
        assert_eq!(
            lines,
            ["⚠ acme still scanning for changes, so nothing was confirmed"]
        );
        assert_eq!(
            result.unwrap_err(),
            "the scan took longer than 20s: roam handoff --timeout 60"
        );
    }

    #[test]
    fn handoff_pending_and_nobody() {
        let (lines, outcome) = handoff_report(
            &handoff(json!({
                "clean": false, "nobody": false, "peers": [], "pending": { "desktop": 4 },
                "sent": [], "waited_secs": 20
            })),
            20,
            &[],
        );
        assert_eq!(lines, ["⚠ desktop still needs 4 files"]);
        assert!(
            outcome
                .unwrap_err()
                .contains("not everything arrived within 20s")
        );

        let (lines, outcome) = handoff_report(
            &handoff(json!({
                "clean": false, "nobody": true, "peers": [], "pending": {},
                "sent": [], "waited_secs": 0
            })),
            20,
            &["mini".to_string()],
        );
        assert_eq!(
            lines[0],
            "⚠ no other machine is online (mini isn't connected), so nothing was confirmed"
        );
        assert_eq!(outcome, Err(String::new()));
    }

    fn folder_status_at(report: &StatusReport, name: &str) -> Vec<String> {
        folder_status(report, name, Path::new("/h"))
    }

    fn report(known: bool, roots: serde_json::Value) -> StatusReport {
        serde_json::from_value(json!({
            "machine": "laptop", "as_of": 0,
            "transport": { "ok": true }, "roots": roots, "warnings": [],
            "conflicts": 0, "known": known
        }))
        .unwrap()
    }

    fn root(known: bool, machines: &[&str]) -> serde_json::Value {
        json!({
            "id": "acme-id", "path": "/h/src/acme", "name": "acme", "kind": "sync_root",
            "peers": [], "need_items": 0, "state": "", "conflicts": 0,
            "waiting_first_sync": false, "machines": machines, "known": known
        })
    }

    /// Found on a real machine: with the disk full, Syncthing stopped every
    /// folder, and `roam status` only ever said "⇣ 1 file from laptop".
    #[test]
    fn status_says_why_syncthing_stopped_a_folder() {
        let mut stopped = root(true, &["desktop"]);
        stopped["state"] = json!("error");
        stopped["stopped"] = json!("insufficient space on disk for database");
        let lines = folder_status_at(&report(true, json!([stopped.clone()])), "acme");
        assert!(
            lines.contains(
                &"✗ acme: Syncthing stopped syncing it: insufficient space on disk for database"
                    .to_string()
            ),
            "{lines:?}"
        );
        let all = all_status(
            &report(true, json!([stopped])),
            &["desktop".to_string()],
            Path::new("/h"),
        );
        assert!(all.iter().any(|l| l.contains("✗ stopped")), "{all:?}");
        assert!(
            all.iter()
                .any(|l| l.contains("Syncthing stopped syncing it")),
            "{all:?}"
        );
    }

    #[test]
    fn status_unknown_yet_is_never_not_shared() {
        // The daemon has not worked out the folders at all.
        let lines = folder_status_at(&report(false, json!([])), "acme");
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].starts_with("? acme: sync state unknown yet"),
            "{lines:?}"
        );

        // Folders known, transport not answered yet.
        let lines = folder_status_at(&report(false, json!([root(false, &["desktop"])])), "acme");
        assert!(
            lines[0].starts_with("? acme (shared with desktop): sync state unknown yet"),
            "{lines:?}"
        );
        assert!(!lines.iter().any(|l| l.contains("not shared")), "{lines:?}");

        // Report known, this folder not reported on yet.
        let lines = folder_status_at(&report(true, json!([root(false, &[])])), "acme");
        assert!(!lines.iter().any(|l| l.contains("not shared")), "{lines:?}");

        // Known and really without peers.
        let lines = folder_status_at(&report(true, json!([root(true, &[])])), "acme");
        assert_eq!(lines, ["- acme: not shared with another machine"]);
    }

    #[test]
    fn all_status_unknown_yet() {
        let home = Path::new("/h");
        let peers = ["desktop".to_string()];
        let lines = all_status(&report(false, json!([])), &peers, home);
        assert!(
            lines[0].starts_with("? sync state unknown yet"),
            "{lines:?}"
        );
        assert!(!lines.iter().any(|l| l.contains("no folders yet")));

        let lines = all_status(
            &report(false, json!([root(false, &["desktop"])])),
            &peers,
            home,
        );
        assert!(
            lines[0].starts_with("? sync state unknown yet"),
            "{lines:?}"
        );
        let row = lines.iter().find(|l| l.starts_with("acme")).unwrap();
        assert!(row.contains("? unknown yet") && row.ends_with('?'), "{row}");

        let lines = all_status(&report(true, json!([])), &peers, home);
        assert_eq!(
            lines,
            ["no folders yet: roam init in a folder, then roam share <machine>"]
        );
    }

    fn waiting_root(given_up: bool) -> serde_json::Value {
        let mut r = root(true, &["desktop"]);
        r["peers"] = json!([{
            "machine": "desktop", "connected": true, "need_items": 0, "percent": 100.0,
            "state": { "state": "in_sync" }, "line": "✓ in sync with desktop"
        }]);
        r["git_waiting"] = json!([{
            "repo": "/h/src/acme/api", "refs": ["main"], "since": 10, "given_up": given_up
        }]);
        r
    }

    #[test]
    fn status_git_waiting_is_receiving_then_a_warning() {
        let home = Path::new("/h");
        let peers = ["desktop".to_string()];

        let waiting = report(true, json!([waiting_root(false)]));
        let lines = folder_status_at(&waiting, "acme");
        assert!(
            lines.contains(&"  ⇣ api: waiting for git objects from desktop".to_string()),
            "{lines:?}"
        );
        assert!(!lines.iter().any(|l| l.contains('⚠')), "{lines:?}");
        assert_eq!(lines[0], "acme  ~/src/acme · shared with desktop");
        let lines = all_status(&waiting, &peers, home);
        let row = lines.iter().find(|l| l.starts_with("acme")).unwrap();
        assert!(row.contains("⇣ git objects"), "{row}");

        let given_up = report(true, json!([waiting_root(true)]));
        let lines = folder_status_at(&given_up, "acme");
        assert!(
            lines.contains(
                &"⚠ api: main points at commits that never arrived; open desktop".to_string()
            ),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("waiting for git")),
            "{lines:?}"
        );
        let lines = all_status(&given_up, &peers, home);
        let row = lines.iter().find(|l| l.starts_with("acme")).unwrap();
        assert!(!row.contains("git objects"), "{row}");
        assert!(
            lines.last().unwrap().starts_with("⚠ api: main points"),
            "{lines:?}"
        );

        // Older daemons leave the field out.
        assert!(
            report(true, json!([root(true, &[])])).roots[0]
                .git_waiting
                .is_empty()
        );
    }

    /// Emoji are two columns wide: the table lines up by columns, not
    /// characters.
    #[test]
    fn the_table_lines_up_emoji() {
        let lines = table(&[
            vec!["folder".into(), "laptop".into(), "mini".into()],
            vec!["acme".into(), "✅".into(), "✅ in sync".into()],
            vec![
                "roam-trial".into(),
                "❌ stopped".into(),
                "📥 receiving 1 file".into(),
            ],
        ]);
        // Where each cell after the first starts, in terminal columns.
        let starts = |line: &str| -> Vec<usize> {
            line.char_indices()
                .filter(|(n, c)| *c != ' ' && line[..*n].ends_with("   "))
                .map(|(n, _)| glyphs::width(&line[..n]))
                .collect()
        };
        let column = |line: &str, i: usize| starts(line)[i];
        assert_eq!(column(&lines[0], 1), column(&lines[1], 1), "{lines:#?}");
        assert_eq!(column(&lines[0], 1), column(&lines[2], 1), "{lines:#?}");
        assert_eq!(column(&lines[0], 0), column(&lines[2], 0), "{lines:#?}");
    }

    #[test]
    fn git_waiting_names() {
        let mut r = waiting_root(false);
        r["git_waiting"] = json!([
            { "repo": "/h/src/acme", "refs": ["main", "tags/v1"], "since": 1, "given_up": true },
            { "repo": "/h/src/acme/services/api", "refs": ["main"], "since": 1, "given_up": false }
        ]);
        r["peers"][0]["connected"] = json!(false);
        r["machines"] = json!(["desktop", "mini"]);
        let root: RootStatus = serde_json::from_value(r).unwrap();
        assert_eq!(
            git_receiving(&root),
            ["⇣ services/api: waiting for git objects from desktop, mini"]
        );
        assert_eq!(
            git_given_up(&root),
            ["⚠ acme: main, tags/v1 point at commits that never arrived; open the other machine"]
        );

        // Found on a real machine: 230 refs on one line. Five at most.
        let mut r = waiting_root(false);
        let refs: Vec<String> = (1..=8).map(|i| format!("b{i}")).collect();
        r["git_waiting"] = json!([
            { "repo": "/h/src/acme", "refs": refs, "since": 1, "given_up": true }
        ]);
        let root: RootStatus = serde_json::from_value(r).unwrap();
        assert_eq!(
            git_given_up(&root),
            [
                "⚠ acme: b1, b2, b3, b4, b5 and 3 more point at commits that never arrived; open desktop"
            ]
        );
    }
}

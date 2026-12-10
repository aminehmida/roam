//! `roam resume`: pick a session and build the command that relaunches it
//! in its folder, under the profile that owns it. The CLI execs the plan.

use crate::error::{Error, Result};
use crate::index::Session;
use roam_core::{ContextKind, Layout};
use roam_profiles::Registry;
use roam_profiles::adapter::expand_with;
use roam_profiles::env::environment;
use roam_profiles::resolve::{Overrides, Resolved, Source, resolve_all};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// What to exec to resume a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: String,
    pub args: Vec<String>,
    /// The directory to start in: where the session ran.
    pub cwd: PathBuf,
    /// Variables to set: the owning profile for the agent, and the
    /// directory's profiles for every other tool.
    pub env: BTreeMap<String, String>,
    /// Variables to remove from the inherited environment: the agent's
    /// profile variable when the session belongs to the default profile.
    pub unset: Vec<String>,
    pub agent: String,
    pub session_id: String,
    /// `default`, the context name or the profile name.
    pub profile: String,
    /// Problems rendering the environment, worth showing before the exec.
    pub warnings: Vec<String>,
}

impl LaunchPlan {
    /// `claude --resume 6f1c… (profile: acme)`.
    pub fn display(&self) -> String {
        let mut words = vec![self.program.clone()];
        words.extend(self.args.iter().cloned());
        format!("{} (profile: {})", words.join(" "), self.profile)
    }
}

/// Pick a session from a list (as [`crate::list_sessions`] returned it and
/// the user saw it). In order: an exact id, a position in the list
/// (`1` is the first), a unique id prefix.
pub fn select<'a>(sessions: &'a [Session], selector: &str) -> Result<&'a Session> {
    let selector = selector.trim();
    if selector.is_empty() {
        return Err(Error::NoSuchSession(String::new()));
    }
    if let Some(session) = unique(sessions, selector, |id| id == selector)? {
        return Ok(session);
    }
    if selector.bytes().all(|b| b.is_ascii_digit())
        && let Ok(position) = selector.parse::<usize>()
        && (1..=sessions.len()).contains(&position)
    {
        return Ok(&sessions[position - 1]);
    }
    let lower = selector.to_ascii_lowercase();
    unique(sessions, selector, |id| {
        id.to_ascii_lowercase().starts_with(&lower)
    })?
    .ok_or_else(|| Error::NoSuchSession(selector.to_string()))
}

/// The one session whose id passes `test`. The same transcript reached
/// through two profiles is one session.
fn unique<'a>(
    sessions: &'a [Session],
    selector: &str,
    test: impl Fn(&str) -> bool,
) -> Result<Option<&'a Session>> {
    let hits: Vec<&Session> = sessions.iter().filter(|s| test(&s.id)).collect();
    match hits.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(one)),
        many => Err(Error::AmbiguousSession {
            selector: selector.to_string(),
            candidates: many
                .iter()
                .map(|s| format!("{} ({} {})", s.id, s.agent, s.profile.label()))
                .collect(),
        }),
    }
}

/// The launch plan for a session: the adapter's `resume` command, the
/// session's directory and the environment of the profile that owns it,
/// whatever directory `roam resume` was typed in.
///
/// Fails with [`Error::DirectoryMissing`] when the session's directory is
/// not on this machine, and [`Error::DirectoryUnknown`] when the transcript
/// does not record one.
pub fn plan(session: &Session, layout: &Layout, registry: &Registry) -> Result<LaunchPlan> {
    let adapter = registry
        .get(&session.agent)
        .ok_or_else(|| Error::NotAnAgent(session.agent.clone()))?;
    let sessions = adapter
        .sessions
        .as_ref()
        .ok_or_else(|| Error::NotAnAgent(session.agent.clone()))?;
    let cwd = session.cwd.clone().ok_or_else(|| Error::DirectoryUnknown {
        id: session.id.clone(),
        transcript: session.path.clone(),
    })?;
    if !cwd.is_dir() {
        return Err(Error::DirectoryMissing {
            id: session.id.clone(),
            dir: cwd,
            machine: session.machine.clone(),
        });
    }

    let machine = layout.machine_name()?;
    let profile = &session.profile;
    let ctx = profile.context().unwrap_or(&cwd);
    let mut words = Vec::new();
    for word in sessions.resume.split_whitespace() {
        words.push(expand_with(word, |name| match name {
            "id" => Some(session.id.clone()),
            "home" => Some(profile.home.display().to_string()),
            "ctx" => Some(ctx.display().to_string()),
            "machine" => machine.clone(),
            _ => None,
        })?);
    }
    let mut words = words.into_iter();
    let program = words
        .next()
        .ok_or_else(|| Error::Other(format!("{}: empty resume command", session.agent)))?;

    // The directory's profiles for every tool, then the agent pinned to the
    // profile that owns the session. The tool's normal home is "nothing
    // set": naming it explicitly could change how the agent stores logins.
    let chain = layout.chain(&cwd)?;
    let mut resolved = resolve_all(&chain, registry, &Overrides::default(), layout)?;
    let is_normal_home = adapter.default_home(&layout.home).as_deref() == Some(&profile.home);
    resolved.retain(|item| item.tool != session.agent);
    resolved.push(Resolved {
        tool: session.agent.clone(),
        home: (!is_normal_home).then(|| profile.home.clone()),
        source: if is_normal_home {
            Source::Default
        } else {
            Source::Context
        },
        context: profile.context().map(PathBuf::from),
        profile: None,
        decl: None,
        chain: Vec::new(),
    });
    let ctx_fallback = chain
        .iter()
        .find(|c| c.kind != ContextKind::Root)
        .map(|c| c.root.as_path())
        .unwrap_or(&cwd);
    let environment =
        environment(&resolved, registry, machine.as_deref(), ctx_fallback).for_child();
    let env = environment.vars();
    let unset = adapter
        .env
        .keys()
        .filter(|name| !env.contains_key(*name))
        .cloned()
        .collect();

    Ok(LaunchPlan {
        program,
        args: words.collect(),
        cwd,
        env,
        unset,
        agent: session.agent.clone(),
        session_id: session.id.clone(),
        profile: profile.label(),
        warnings: environment.warnings,
    })
}

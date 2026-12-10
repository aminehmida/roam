//! `roam adapter new | check | ls`. No daemon needed.

use crate::args::Args;
use crate::util::{self, Result, fail, tilde, usage};
use roam_core::Layout;
use roam_profiles::Registry;
use roam_profiles::adapter::{self, AdapterSource, Issue, Severity};
use std::path::{Path, PathBuf};

pub fn adapter(mut args: Args) -> Result {
    match args.next().as_deref() {
        Some("new") => new(args),
        Some("check") => check(args),
        Some("ls") | Some("list") => ls(args),
        Some(other) => Err(usage(format!(
            "unknown adapter command {other:?}: new, check or ls"
        ))),
        None => Err(usage("roam adapter new <tool> | check [tool] | ls")),
    }
}

fn new(mut args: Args) -> Result {
    let tool = args.need("tool")?;
    args.finish()?;
    let layout = util::layout()?;
    let path = adapter::user_adapter_path(&tool, &layout)?;
    if path.exists() {
        return Err(fail(format!(
            "{} exists already: edit it, then roam adapter check {tool}",
            tilde(&path, &layout.home)
        )));
    }
    let text = adapter::template(&tool)?;
    roam_core::config::write_atomic(&path, text.as_bytes())?;
    say!("✓ created {}", tilde(&path, &layout.home));
    if Registry::built_in().get(&tool).is_some() {
        say!("⚠ it replaces the built-in {tool} adapter");
    }
    say!("→ edit it, then: roam adapter check {tool}");
    Ok(())
}

/// Print a file's results; true when it has no error.
fn report(label: &str, text: &str, only: Option<&str>) -> bool {
    let (adapters, issues) = adapter::check_text(text);
    let mut ok = true;
    let file_issues: Vec<&Issue> = issues.iter().filter(|i| i.tool.is_empty()).collect();
    for issue in &file_issues {
        let mark = if issue.severity == Severity::Error {
            ok = false;
            "✗"
        } else {
            "⚠"
        };
        say!("{mark} {label}: {}", issue.message);
    }
    for found in adapters.iter().filter(|a| only.is_none_or(|t| a.name == t)) {
        let mine: Vec<&Issue> = issues.iter().filter(|i| i.tool == found.name).collect();
        let errors = mine.iter().any(|i| i.severity == Severity::Error);
        ok &= !errors;
        let mark = if errors { "✗" } else { "✓" };
        say!("{mark} {}: {}", found.name, found.summary());
        for issue in mine {
            let mark = if issue.severity == Severity::Error {
                "✗"
            } else {
                "⚠"
            };
            say!("  {mark} {}", issue.message);
        }
    }
    if let Some(tool) = only
        && !adapters.iter().any(|a| a.name == tool)
        && file_issues.is_empty()
    {
        say!("✗ {label}: no [tool.{tool}] table");
        ok = false;
    }
    ok
}

fn check_file(path: &Path, layout: &Layout, only: Option<&str>) -> Result<bool> {
    let text =
        std::fs::read_to_string(path).map_err(|e| fail(format!("{}: {e}", path.display())))?;
    Ok(report(&tilde(path, &layout.home), &text, only))
}

fn check(mut args: Args) -> Result {
    let target = args.next();
    args.finish()?;
    let layout = util::layout()?;
    let ok = match target {
        Some(target) if target.ends_with(".toml") || target.contains('/') => {
            check_file(&util::cwd()?.join(&target), &layout, None)?
        }
        Some(tool) => {
            let path = adapter::user_adapter_path(&tool, &layout)?;
            if path.is_file() {
                check_file(&path, &layout, Some(&tool))?
            } else {
                // A tool defined in another file, or a built-in.
                let registry = Registry::load(&layout)?;
                match (registry.get(&tool), registry.source(&tool)) {
                    (Some(_), Some(AdapterSource::User(file))) => {
                        check_file(file, &layout, Some(&tool))?
                    }
                    (Some(found), _) => {
                        let issues = adapter::check(found);
                        let errors = issues.iter().any(|i| i.severity == Severity::Error);
                        say!(
                            "{} {}: {} (built-in)",
                            if errors { "✗" } else { "✓" },
                            tool,
                            found.summary()
                        );
                        for issue in &issues {
                            let mark = if issue.severity == Severity::Error {
                                "✗"
                            } else {
                                "⚠"
                            };
                            say!("  {mark} {}", issue.message);
                        }
                        !errors
                    }
                    (None, _) => {
                        return Err(fail(format!(
                            "no adapter for {tool}: roam adapter new {tool}"
                        )));
                    }
                }
            }
        }
        None => {
            let dir = layout.adapters_dir();
            let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
                        .collect()
                })
                .unwrap_or_default();
            files.sort();
            if files.is_empty() {
                say!(
                    "no adapter files in {} (roam adapter new <tool>)",
                    tilde(&dir, &layout.home)
                );
            }
            let mut ok = true;
            for file in &files {
                ok &= check_file(file, &layout, None)?;
            }
            ok
        }
    };
    if ok { Ok(()) } else { Err(fail("")) }
}

fn ls(args: Args) -> Result {
    args.finish()?;
    let layout = util::layout()?;
    let registry = Registry::load(&layout)?;
    let rows: Vec<(String, String, String)> = registry
        .iter()
        .map(|(found, source)| {
            let source = match source {
                AdapterSource::BuiltIn => "built-in".to_string(),
                AdapterSource::User(path) => tilde(path, &layout.home),
            };
            (found.name.clone(), source, found.summary())
        })
        .collect();
    let w0 = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0);
    let w1 = rows.iter().map(|r| r.1.chars().count()).max().unwrap_or(0);
    for (tool, source, summary) in &rows {
        say!("{tool:<w0$}  {source:<w1$}  {summary}");
    }
    for problem in &registry.problems {
        say!(
            "⚠ {}: {}",
            tilde(&problem.path, &layout.home),
            problem.message
        );
    }
    Ok(())
}

//! The doctor table (DESIGN.md §15): one column per machine, built from
//! the machine state files, as structured rows and as aligned text.

use crate::Result;
use crate::keys;
use crate::util::{age, tilde, version_numbers};
use roam_core::Layout;
use roam_core::state::{Check, MachineState};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    /// `✓`
    Ok,
    /// `✗`
    Fail,
    /// `⚠`: advice, or a version that drifted.
    Warn,
    /// `⇣`: something still has to arrive or be installed.
    Pending,
    /// `?`: the machine has no recent state file.
    Unknown,
    /// No symbol: a plain value, or `-` when the machine has nothing to
    /// say about this row.
    None,
}

impl Mark {
    pub fn symbol(self) -> &'static str {
        match self {
            Mark::Ok => "✓",
            Mark::Fail => "✗",
            Mark::Warn => "⚠",
            Mark::Pending => "⇣",
            Mark::Unknown => "?",
            Mark::None => "",
        }
    }

    /// [`Mark::symbol`] as an emoji, for terminals that show them.
    pub fn emoji(self) -> &'static str {
        match self {
            Mark::Ok => "✅",
            Mark::Fail => "❌",
            Mark::Warn => "⚠️",
            Mark::Pending => "📥",
            Mark::Unknown => "❓",
            Mark::None => "",
        }
    }

    fn is_problem(self) -> bool {
        matches!(self, Mark::Fail | Mark::Warn | Mark::Pending)
    }

    fn severity(self) -> u8 {
        match self {
            Mark::Fail => 3,
            Mark::Pending => 2,
            Mark::Warn => 1,
            _ => 0,
        }
    }

    fn color(self) -> &'static str {
        match self {
            Mark::Ok => "\x1b[32m",
            Mark::Fail => "\x1b[31m",
            Mark::Warn | Mark::Pending => "\x1b[33m",
            Mark::Unknown | Mark::None => "\x1b[2m",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Cell {
    pub mark: Mark,
    pub text: String,
    /// The command that fixes it: as is for this machine, `on <machine>:
    /// <command>` for another one.
    pub hint: Option<String>,
}

impl Cell {
    fn new(mark: Mark, text: impl Into<String>, hint: Option<String>) -> Cell {
        Cell {
            mark,
            text: text.into(),
            hint,
        }
    }

    fn absent() -> Cell {
        Cell::new(Mark::None, "", None)
    }

    fn is_absent(&self) -> bool {
        self.mark == Mark::None && self.text.is_empty()
    }
}

/// The groups of rows, in the order of §15.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    Transport,
    Logins,
    Tools,
    Versions,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub section: Section,
    /// The first column: a context's name, `tools`, or empty.
    pub group: String,
    /// The context's path, for rows about one context.
    pub context: Option<String>,
    pub label: String,
    /// One per column of the table.
    pub cells: Vec<Cell>,
    /// Version rows: the machines differ.
    pub drift: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnStatus {
    Fresh,
    /// The state file is older than the limit: shown as unknown.
    Stale,
    /// No state file, or one that cannot be read.
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Column {
    pub machine: String,
    pub this_machine: bool,
    pub status: ColumnStatus,
    /// How old the state file is, when there is one.
    pub age_secs: Option<i64>,
}

impl Column {
    fn header(&self) -> String {
        match (self.status, self.age_secs) {
            _ if self.this_machine => format!("{} (here)", self.machine),
            // Another machine's results are as old as its state file.
            (ColumnStatus::Fresh, Some(secs)) if secs >= 60 => {
                format!("{} ({} ago)", self.machine, age(secs))
            }
            (ColumnStatus::Fresh, _) => self.machine.clone(),
            (ColumnStatus::Stale, Some(secs)) => format!("{} ({} old)", self.machine, age(secs)),
            _ => format!("{} (no state)", self.machine),
        }
    }
}

/// A machine's fix commands, each with the (row, column) cells it fixes.
pub type MachineFixes = (String, Vec<(String, Vec<(usize, usize)>)>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Table {
    pub this_machine: Option<String>,
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    /// Lines for under the table: machines without a recent state.
    pub notes: Vec<String>,
}

/// What a table is built from.
pub struct TableInput<'a> {
    pub this_machine: Option<&'a str>,
    /// `$HOME`, to name contexts (`~`, `src/acme`).
    pub home: &'a Path,
    /// The transport's name: `syncthing`.
    pub transport_name: &'a str,
    /// The columns in order, each with its state file if it has one.
    pub machines: Vec<(String, Option<MachineState>)>,
    pub now: i64,
    pub stale_after_secs: i64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RenderOptions {
    /// ANSI colours. Off gives plain text.
    pub color: bool,
    /// Emoji marks (`✅`) in place of the symbols (`✓`). Widths are counted
    /// in terminal columns either way.
    pub emoji: bool,
}

/// Label, the mark of a failing check, and whether a passing check shows
/// its detail.
fn style(name: &str) -> (&str, Mark, bool) {
    match name {
        keys::SERVICE => ("roam service", Mark::Fail, false),
        keys::SHELL_HOOK => ("shell hook", Mark::Fail, false),
        keys::SLEEP => ("idle sleep", Mark::Warn, false),
        keys::GIT_INCLUDE => ("git include", Mark::Fail, false),
        keys::GIT_IDENTITY => ("git identity", Mark::Fail, false),
        keys::GIT_EXCLUDE => ("git exclude", Mark::Warn, false),
        keys::SECRETS => ("plain-text secrets", Mark::Warn, false),
        keys::IGNORES => ("ignore files", Mark::Fail, false),
        keys::FOLDERS => ("folders", Mark::Warn, false),
        keys::CONFLICTS => ("conflicts", Mark::Warn, false),
        keys::RETENTION => ("transcript retention", Mark::Warn, true),
        keys::LEAK_DOCKER => ("docker build", Mark::Warn, false),
        keys::LEAK_NPM => ("npm publish", Mark::Warn, false),
        keys::GIT_OPTIONAL_LOCKS => ("GIT_OPTIONAL_LOCKS", Mark::Warn, false),
        keys::AUTOFETCH => ("IDE auto-fetch", Mark::Warn, false),
        keys::TRANSPORT => ("transport", Mark::Fail, false),
        keys::TRANSPORT_LOGIN => ("transport at login", Mark::Warn, false),
        keys::MISE => ("mise", Mark::Fail, false),
        keys::MISE_TRUST => ("mise trust", Mark::Fail, false),
        keys::MISE_TOOLS => ("mise tools", Mark::Pending, false),
        other => (other, Mark::Fail, false),
    }
}

/// The label of a check name, as the table shows it.
pub fn label(name: &str) -> &str {
    style(name).0
}

/// Names that have their own rows before the "other" section.
const OWN_ROWS: &[&str] = &[
    keys::TRANSPORT,
    keys::TRANSPORT_LOGIN,
    keys::MISE,
    keys::MISE_TRUST,
    keys::MISE_TOOLS,
    keys::LOGIN,
];

const OTHER_ORDER: &[&str] = &[
    keys::SERVICE,
    keys::SHELL_HOOK,
    keys::SLEEP,
    keys::GIT_INCLUDE,
    keys::IGNORES,
    keys::FOLDERS,
    keys::CONFLICTS,
    keys::GIT_OPTIONAL_LOCKS,
    keys::GIT_IDENTITY,
    keys::GIT_EXCLUDE,
    keys::SECRETS,
    keys::RETENTION,
    keys::LEAK_DOCKER,
    keys::LEAK_NPM,
    keys::AUTOFETCH,
];

struct Item<'a> {
    /// What the check is about inside the row: a context or a tool.
    scope: Option<String>,
    check: &'a Check,
    fail: Mark,
    show_ok: bool,
}

/// Several checks as one cell: the worst mark, the failing details.
fn aggregate(items: &[Item]) -> Cell {
    if items.is_empty() {
        return Cell::absent();
    }
    let failing: Vec<&Item> = items.iter().filter(|i| !i.check.ok).collect();
    if failing.is_empty() {
        let mut texts: Vec<&str> = Vec::new();
        for item in items.iter().filter(|i| i.show_ok) {
            let detail = item.check.detail.as_str();
            if !detail.is_empty() && !texts.contains(&detail) {
                texts.push(detail);
            }
        }
        return Cell::new(Mark::Ok, texts.join(", "), None);
    }
    let mark = failing
        .iter()
        .map(|i| i.fail)
        .max_by_key(|m| m.severity())
        .unwrap_or(Mark::Fail);
    let text = failing
        .iter()
        .map(|i| match (&i.scope, i.check.detail.as_str()) {
            (Some(scope), "") => scope.clone(),
            (Some(scope), detail) => format!("{scope}: {detail}"),
            (None, detail) => detail.to_string(),
        })
        .collect::<Vec<_>>()
        .join("; ");
    let mut fixes: Vec<&str> = Vec::new();
    for fix in failing.iter().filter_map(|i| i.check.fix.as_deref()) {
        if !fixes.contains(&fix) {
            fixes.push(fix);
        }
    }
    Cell::new(mark, text, (!fixes.is_empty()).then(|| fixes.join("; ")))
}

/// Short names for context paths: the folder name, the path under home
/// when two folders share a name, `~` for home.
fn context_names(paths: &BTreeSet<String>, home: &Path) -> BTreeMap<String, String> {
    let base = |path: &str| -> String {
        if Path::new(path) == home {
            return "~".to_string();
        }
        Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string())
    };
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for path in paths {
        *counts.entry(base(path)).or_default() += 1;
    }
    paths
        .iter()
        .map(|path| {
            let short = base(path);
            let name = if counts[&short] > 1 {
                let long = tilde(Path::new(path), home);
                long.strip_prefix("~/").unwrap_or(&long).to_string()
            } else {
                short
            };
            (path.clone(), name)
        })
        .collect()
}

struct Builder<'a> {
    columns: Vec<Column>,
    /// The state of each fresh column.
    states: Vec<Option<&'a MachineState>>,
    rows: Vec<Row>,
}

impl<'a> Builder<'a> {
    fn fresh(&self) -> impl Iterator<Item = &'a MachineState> + '_ {
        self.states.iter().filter_map(|s| *s)
    }

    /// Add a row, unless no machine has anything to say about it.
    fn row(
        &mut self,
        section: Section,
        group: &str,
        context: Option<&str>,
        label: &str,
        cell: impl Fn(&MachineState) -> Cell,
    ) {
        let mut any = false;
        let cells: Vec<Cell> = self
            .columns
            .iter()
            .zip(&self.states)
            .map(|(column, state)| {
                let Some(state) = state else {
                    return Cell::new(Mark::Unknown, "", None);
                };
                let mut cell = cell(state);
                any |= !cell.is_absent();
                if !column.this_machine {
                    cell.hint = cell.hint.map(|h| format!("on {}: {h}", column.machine));
                }
                cell
            })
            .collect();
        if any {
            self.rows.push(Row {
                section,
                group: group.to_string(),
                context: context.map(str::to_string),
                label: label.to_string(),
                cells,
                drift: false,
            });
        }
    }
}

impl Table {
    /// Build the table from every machine's state file: this machine
    /// first, then the others of the control config by name.
    pub fn load(
        layout: &Layout,
        transport_name: &str,
        now: i64,
        stale_after_secs: i64,
    ) -> Result<Table> {
        let me = layout.machine_name()?;
        let control = layout.load_control()?;
        let mut names: Vec<String> = me.iter().cloned().collect();
        names.extend(
            control
                .machines
                .keys()
                .filter(|m| Some(*m) != me.as_ref())
                .cloned(),
        );
        let machines = names
            .into_iter()
            .map(|name| {
                // An unreadable file counts as no file.
                let state = layout.load_machine_state(&name).ok().flatten();
                (name, state)
            })
            .collect();
        Ok(Table::build(&TableInput {
            this_machine: me.as_deref(),
            home: &layout.home,
            transport_name,
            machines,
            now,
            stale_after_secs,
        }))
    }

    pub fn build(input: &TableInput) -> Table {
        let mut columns = Vec::new();
        let mut states = Vec::new();
        let mut notes = Vec::new();
        for (machine, state) in &input.machines {
            let age_secs = state.as_ref().map(|s| (input.now - s.updated).max(0));
            let status = match age_secs {
                None => ColumnStatus::Missing,
                Some(secs) if secs > input.stale_after_secs => ColumnStatus::Stale,
                Some(_) => ColumnStatus::Fresh,
            };
            match (status, age_secs) {
                (ColumnStatus::Stale, Some(secs)) => notes.push(format!(
                    "{machine}: last reported {} ago. On {machine}: roam doctor",
                    age(secs)
                )),
                (ColumnStatus::Missing, _) => notes.push(format!(
                    "{machine}: no state file yet. On {machine}: roam doctor"
                )),
                _ => {}
            }
            states.push(state.as_ref().filter(|_| status == ColumnStatus::Fresh));
            columns.push(Column {
                machine: machine.clone(),
                this_machine: Some(machine.as_str()) == input.this_machine,
                status,
                age_secs,
            });
        }
        let mut b = Builder {
            columns,
            states,
            rows: Vec::new(),
        };

        let mut context_paths: BTreeSet<String> = BTreeSet::new();
        for state in b.fresh() {
            context_paths.extend(
                state
                    .logins
                    .keys()
                    .filter_map(|k| keys::parse_login(k))
                    .map(|(ctx, _)| ctx.to_string()),
            );
            context_paths.extend(
                state
                    .checks
                    .keys()
                    .filter_map(|k| keys::parse(k).context)
                    .map(str::to_string),
            );
        }
        let names = context_names(&context_paths, input.home);
        let name_of = |path: &str| names.get(path).cloned().unwrap_or_else(|| path.to_string());

        // 1. The transport.
        b.row(
            Section::Transport,
            "",
            None,
            input.transport_name,
            |state| {
                let items: Vec<Item> = [keys::TRANSPORT, keys::TRANSPORT_LOGIN]
                    .iter()
                    .filter_map(|name| {
                        state.checks.get(*name).map(|check| Item {
                            scope: None,
                            check,
                            fail: style(name).1,
                            show_ok: false,
                        })
                    })
                    .collect();
                aggregate(&items)
            },
        );

        // 2. Logins, per context.
        let mut logins: BTreeSet<(String, String)> = BTreeSet::new();
        for state in b.fresh() {
            logins.extend(
                state
                    .logins
                    .keys()
                    .filter_map(|k| keys::parse_login(k))
                    .map(|(ctx, tool)| (ctx.to_string(), tool.to_string())),
            );
        }
        for (ctx, tool) in &logins {
            let login_key = format!("{ctx}#{tool}");
            let why_key = format!("{}:{login_key}", keys::LOGIN);
            b.row(
                Section::Logins,
                &name_of(ctx),
                Some(ctx),
                &format!("{tool} login"),
                |state| match (state.logins.get(&login_key), state.checks.get(&why_key)) {
                    (Some(true), _) => Cell::new(Mark::Ok, "", None),
                    (Some(false), Some(why)) if why.unknown => {
                        Cell::new(Mark::Unknown, "", why.fix.clone())
                    }
                    (Some(false), Some(why)) => {
                        Cell::new(Mark::Fail, why.detail.clone(), why.fix.clone())
                    }
                    (Some(false), None) => {
                        Cell::new(Mark::Fail, "", Some(format!("roam login {tool}")))
                    }
                    (None, _) => Cell::absent(),
                },
            );
        }

        // 3. Tools.
        b.row(Section::Tools, "tools", None, "mise", |state| {
            let items: Vec<Item> = state
                .checks
                .iter()
                .filter_map(|(key, check)| {
                    let key = keys::parse(key);
                    matches!(key.name, keys::MISE | keys::MISE_TRUST | keys::MISE_TOOLS).then(
                        || Item {
                            scope: key.context.map(&name_of),
                            check,
                            fail: style(key.name).1,
                            show_ok: false,
                        },
                    )
                })
                .collect();
            aggregate(&items)
        });

        // 4. Versions, with a drift marker.
        let mut tools: BTreeSet<String> = BTreeSet::new();
        for state in b.fresh() {
            tools.extend(state.versions.keys().cloned());
        }
        for tool in &tools {
            let before = b.rows.len();
            b.row(
                Section::Versions,
                "",
                None,
                &format!("{tool} version"),
                |state| match state.versions.get(tool) {
                    Some(version) => Cell::new(Mark::None, version.clone(), None),
                    None => Cell::absent(),
                },
            );
            if let Some(row) = b.rows.get_mut(before) {
                mark_drift(row, tool, &b.columns);
            }
        }

        // 5. The rest: machine-wide checks, then per context.
        let mut others: BTreeSet<(Option<String>, String)> = BTreeSet::new();
        for state in b.fresh() {
            for key in state.checks.keys() {
                let key = keys::parse(key);
                if !OWN_ROWS.contains(&key.name) {
                    others.insert((key.context.map(str::to_string), key.name.to_string()));
                }
            }
        }
        let rank = |name: &str| {
            OTHER_ORDER
                .iter()
                .position(|n| *n == name)
                .unwrap_or(OTHER_ORDER.len())
        };
        let mut others: Vec<(Option<String>, String)> = others.into_iter().collect();
        others.sort_by(|a, b| (&a.0, rank(&a.1), &a.1).cmp(&(&b.0, rank(&b.1), &b.1)));
        for (ctx, name) in &others {
            let (label, fail, show_ok) = style(name);
            let group = ctx.as_deref().map(&name_of).unwrap_or_default();
            b.row(Section::Other, &group, ctx.as_deref(), label, |state| {
                let items: Vec<Item> = state
                    .checks
                    .iter()
                    .filter_map(|(key, check)| {
                        let key = keys::parse(key);
                        (key.name == name && key.context == ctx.as_deref()).then(|| Item {
                            scope: key.tool.map(str::to_string),
                            check,
                            fail,
                            show_ok,
                        })
                    })
                    .collect();
                aggregate(&items)
            });
        }

        Table {
            this_machine: input.this_machine.map(str::to_string),
            columns: b.columns,
            rows: b.rows,
            notes,
        }
    }

    /// Cells that show a failure, a warning or something pending.
    pub fn problems(&self) -> usize {
        self.rows
            .iter()
            .flat_map(|r| &r.cells)
            .filter(|c| c.mark.is_problem())
            .count()
    }

    /// Each machine's fixes, in column order: the command (without its
    /// `on <machine>:` prefix) and the cells that need it, as (row, column).
    /// A command needed by several cells is listed once.
    pub fn fixes(&self) -> Vec<MachineFixes> {
        let mut out = Vec::new();
        for (c, column) in self.columns.iter().enumerate() {
            let prefix = format!("on {}: ", column.machine);
            let mut commands: Vec<(String, Vec<(usize, usize)>)> = Vec::new();
            for (r, row) in self.rows.iter().enumerate() {
                let Some(hint) = row.cells.get(c).and_then(|cell| cell.hint.as_deref()) else {
                    continue;
                };
                let hint = hint.strip_prefix(&prefix).unwrap_or(hint).to_string();
                match commands.iter_mut().find(|(h, _)| *h == hint) {
                    Some((_, cells)) => cells.push((r, c)),
                    None => commands.push((hint, vec![(r, c)])),
                }
            }
            if !commands.is_empty() {
                out.push((column.machine.clone(), commands));
            }
        }
        out
    }

    /// `2 to fix, 3 warnings, 4 unknown`, or that all is well.
    pub fn summary(&self) -> String {
        let count = |mark: Mark| {
            self.rows
                .iter()
                .flat_map(|r| &r.cells)
                .filter(|c| c.mark == mark)
                .count()
        };
        let mut parts = Vec::new();
        let fail = count(Mark::Fail);
        let warn = count(Mark::Warn) + count(Mark::Pending);
        let unknown = count(Mark::Unknown);
        if fail > 0 {
            parts.push(format!("{fail} to fix"));
        }
        if warn > 0 {
            parts.push(format!("{warn} to look at"));
        }
        if unknown > 0 {
            parts.push(format!("{unknown} unknown"));
        }
        if parts.is_empty() {
            let machines: Vec<&str> = self.columns.iter().map(|c| c.machine.as_str()).collect();
            format!("all good on {}", machines.join(" and "))
        } else {
            parts.join(", ")
        }
    }

    /// Aligned text. Widths count terminal columns, so `✓ ✗ ⇣ ⚠` line up.
    /// Found on a real machine: fix hints trailed each row out to column
    /// 175, the same one four times. Each cell that needs a fix carries a
    /// reference, `[1]`, and the commands follow the table, per machine,
    /// each once.
    pub fn render(&self, options: &RenderOptions) -> String {
        let width = UnicodeWidthStr::width;
        let fixes = self.fixes();
        let mut refs: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        let mut n = 0;
        for (_, commands) in &fixes {
            for (_, cells) in commands {
                n += 1;
                for cell in cells {
                    refs.insert(*cell, n);
                }
            }
        }
        let text_of = |r: usize, c: usize, color: bool| {
            let row = &self.rows[r];
            let text = cell_text(row, &row.cells[c], color, options.emoji);
            match refs.get(&(r, c)) {
                Some(n) => format!("{text} [{n}]"),
                None => text,
            }
        };
        let group_width = self
            .rows
            .iter()
            .map(|r| width(r.group.as_str()))
            .max()
            .unwrap_or(0);
        let left = |row: &Row, show_group: bool| -> String {
            if row.group.is_empty() {
                return row.label.clone();
            }
            let group = if show_group { row.group.as_str() } else { "" };
            format!("{}  {}", pad(group, group_width), row.label)
        };
        let left_width = self
            .rows
            .iter()
            .map(|r| width(left(r, true).as_str()))
            .max()
            .unwrap_or(0);
        let headers: Vec<String> = self.columns.iter().map(Column::header).collect();
        let column_widths: Vec<usize> = headers
            .iter()
            .enumerate()
            .map(|(i, header)| {
                (0..self.rows.len())
                    .filter(|r| self.rows[*r].cells.len() > i)
                    .map(|r| width(text_of(r, i, false).as_str()))
                    .chain([width(header.as_str())])
                    .max()
                    .unwrap_or(0)
            })
            .collect();

        let mut out = String::new();
        let mut line = pad("", left_width);
        for (header, w) in headers.iter().zip(&column_widths) {
            line.push_str("  ");
            line.push_str(&pad(header, *w));
        }
        out.push_str(line.trim_end());
        out.push('\n');

        let mut previous_group: Option<(&Section, &str)> = None;
        for (r, row) in self.rows.iter().enumerate() {
            let key = (&row.section, row.group.as_str());
            let show_group = previous_group != Some(key);
            previous_group = Some(key);
            let mut line = pad(&left(row, show_group), left_width);
            for (c, w) in (0..row.cells.len()).zip(&column_widths) {
                let plain = text_of(r, c, false);
                let fill = w.saturating_sub(width(plain.as_str()));
                line.push_str("  ");
                line.push_str(&text_of(r, c, options.color));
                line.push_str(&" ".repeat(fill));
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        if !self.notes.is_empty() {
            out.push('\n');
            for note in &self.notes {
                out.push_str(note);
                out.push('\n');
            }
        }
        out.push('\n');
        out.push_str(&self.summary());
        out.push('\n');
        let mut n = 0;
        for (machine, commands) in &fixes {
            let here = self.this_machine.as_deref() == Some(machine.as_str());
            out.push_str(&if here {
                format!("On {machine} (here)\n")
            } else {
                format!("On {machine}\n")
            });
            for (command, _) in commands {
                n += 1;
                out.push_str(&format!("  [{n}] {command}\n"));
            }
        }
        out
    }
}

/// Mark the machines whose version is behind (or, when versions cannot be
/// ordered, differs from this machine's).
fn mark_drift(row: &mut Row, tool: &str, columns: &[Column]) {
    let known: Vec<(usize, String)> = row
        .cells
        .iter()
        .enumerate()
        .filter(|(_, c)| c.mark == Mark::None && !c.text.is_empty())
        .map(|(i, c)| (i, c.text.clone()))
        .collect();
    let distinct: BTreeSet<&str> = known.iter().map(|(_, v)| v.as_str()).collect();
    if distinct.len() < 2 {
        return;
    }
    row.drift = true;
    let numbers: Option<Vec<Vec<u64>>> = known.iter().map(|(_, v)| version_numbers(v)).collect();
    let behind: Vec<(usize, Option<String>)> = match numbers {
        Some(numbers) => {
            let newest = numbers.iter().max().cloned().unwrap_or_default();
            let newest_text = known
                .iter()
                .zip(&numbers)
                .find(|(_, n)| **n == newest)
                .map(|((_, v), _)| v.clone())
                .unwrap_or_default();
            known
                .iter()
                .zip(&numbers)
                .filter(|(_, n)| **n < newest)
                .map(|((i, _), _)| (*i, Some(format!("update {tool} to {newest_text}"))))
                .collect()
        }
        None => {
            let reference = known
                .iter()
                .find(|(i, _)| columns.get(*i).is_some_and(|c| c.this_machine))
                .or(known.first())
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            known
                .iter()
                .filter(|(_, v)| *v != reference)
                .map(|(i, _)| (*i, None))
                .collect()
        }
    };
    for (index, hint) in behind {
        let cell = &mut row.cells[index];
        cell.mark = Mark::Warn;
        cell.hint = hint.map(|h| match columns.get(index) {
            Some(column) if !column.this_machine => format!("on {}: {h}", column.machine),
            _ => h,
        });
    }
}

fn pad(text: &str, width: usize) -> String {
    let fill = width.saturating_sub(UnicodeWidthStr::width(text));
    format!("{text}{}", " ".repeat(fill))
}

/// A cell as text: `✓`, `✗ detail`, `2.1.311 ⚠`, `-`.
fn cell_text(row: &Row, cell: &Cell, color: bool, emoji: bool) -> String {
    let symbol = if emoji {
        cell.mark.emoji()
    } else {
        cell.mark.symbol()
    };
    let symbol = if color && !symbol.is_empty() {
        format!("{}{symbol}\x1b[0m", cell.mark.color())
    } else {
        symbol.to_string()
    };
    match (symbol.is_empty(), cell.text.is_empty()) {
        (true, true) => "-".to_string(),
        (true, false) => cell.text.clone(),
        (false, true) => symbol,
        (false, false) if row.section == Section::Versions => format!("{} {symbol}", cell.text),
        (false, false) => format!("{symbol} {}", cell.text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(ok: bool, detail: &str, fix: Option<&str>) -> Check {
        Check {
            ok,
            detail: detail.to_string(),
            fix: fix.map(str::to_string),
            unknown: false,
        }
    }

    fn state(machine: &str, updated: i64) -> MachineState {
        MachineState {
            machine: machine.to_string(),
            updated,
            ..MachineState::default()
        }
    }

    fn design_states() -> (MachineState, MachineState) {
        let mut laptop = state("laptop", 1000);
        let mut desktop = state("desktop", 990);
        for s in [&mut laptop, &mut desktop] {
            s.checks
                .insert("transport".into(), check(true, "running", None));
            s.checks.insert(
                "transport.login".into(),
                check(true, "starts at login", None),
            );
            s.logins.insert("/h/src/acme#claude".into(), true);
            s.checks
                .insert("mise".into(), check(true, "installed", None));
            s.checks
                .insert("service".into(), check(true, "running", None));
        }
        laptop.logins.insert("/h/src/acme#glab".into(), true);
        laptop.logins.insert("/h/src/mytool#gh".into(), true);
        desktop.logins.insert("/h/src/acme#glab".into(), false);
        desktop.logins.insert("/h/src/mytool#gh".into(), false);
        laptop.versions.insert("claude".into(), "2.1.335".into());
        desktop.versions.insert("claude".into(), "2.1.311".into());
        laptop
            .checks
            .insert("mise.tools:/h/src/acme".into(), check(true, "", None));
        desktop.checks.insert(
            "mise.tools:/h/src/acme".into(),
            check(false, "2 missing", Some("roam doctor --fix")),
        );
        desktop.checks.insert(
            "sleep".into(),
            check(
                false,
                "sleeps after 1 min idle",
                Some("sudo pmset -a sleep 0"),
            ),
        );
        laptop.checks.insert(
            "sleep".into(),
            check(true, "sleeps after 10 min idle (laptop)", None),
        );
        (laptop, desktop)
    }

    fn build(machines: Vec<(String, Option<MachineState>)>, now: i64) -> Table {
        Table::build(&TableInput {
            this_machine: Some("laptop"),
            home: Path::new("/h"),
            transport_name: "syncthing",
            machines,
            now,
            stale_after_secs: 7 * 86400,
        })
    }

    #[test]
    fn renders_the_design_table() {
        let (laptop, desktop) = design_states();
        let table = build(
            vec![
                ("laptop".into(), Some(laptop)),
                ("desktop".into(), Some(desktop)),
            ],
            1000,
        );
        let text = table.render(&RenderOptions::default());
        let expected = "\
                      laptop (here)  desktop
syncthing             ✓              ✓
acme    claude login  ✓              ✓
        glab login    ✓              ✗ [1]
mytool  gh login      ✓              ✗ [2]
tools   mise          ✓              ⇣ acme: 2 missing [3]
claude version        2.1.335        2.1.311 ⚠ [4]
roam service          ✓              ✓
idle sleep            ✓              ⚠ sleeps after 1 min idle [5]

2 to fix, 3 to look at
On desktop
  [1] roam login glab
  [2] roam login gh
  [3] roam doctor --fix
  [4] update claude to 2.1.335
  [5] sudo pmset -a sleep 0
";
        // Column widths depend on the widest cell; compare shapes line by line.
        let squeeze = |s: &str| -> Vec<String> {
            s.lines()
                .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
                .collect()
        };
        assert_eq!(squeeze(&text), squeeze(expected), "{text}");

        // Every machine column starts at the same terminal column.
        let starts: Vec<usize> = text
            .lines()
            .skip(1)
            .take_while(|l| !l.is_empty())
            .map(|l| {
                let at = l.find(['✓', '2']).unwrap();
                UnicodeWidthStr::width(&l[..at])
            })
            .collect();
        assert!(starts.iter().all(|s| *s == starts[0]), "{text}");
        let second: Vec<usize> = text
            .lines()
            .filter(|l| !l.trim_start().starts_with('['))
            .filter(|l| l.contains("login") || l.starts_with("syncthing"))
            .map(|l| {
                let at = l.rfind(['✓', '✗']).unwrap();
                UnicodeWidthStr::width(&l[..at])
            })
            .collect();
        assert!(second.iter().all(|s| *s == second[0]), "{text}");
        assert!(!text.contains('\x1b'));
        assert_eq!(table.problems(), 5);
    }

    #[test]
    fn color_mode_keeps_the_alignment() {
        let (laptop, desktop) = design_states();
        let table = build(
            vec![
                ("laptop".into(), Some(laptop)),
                ("desktop".into(), Some(desktop)),
            ],
            1000,
        );
        let options = |color, emoji| RenderOptions { color, emoji };
        let plain = table.render(&options(false, false));
        let colored = table.render(&options(true, false));
        assert!(colored.contains("\x1b[32m✓\x1b[0m"));
        assert!(colored.contains("\x1b[31m✗\x1b[0m"));
        let mut stripped = String::new();
        let mut rest = colored.as_str();
        while let Some(start) = rest.find('\x1b') {
            stripped.push_str(&rest[..start]);
            let end = rest[start..].find('m').unwrap();
            rest = &rest[start + end + 1..];
        }
        stripped.push_str(rest);
        assert_eq!(stripped, plain);

        // With emoji, the columns still line up: an emoji is two columns.
        let emoji = table.render(&options(false, true));
        assert!(emoji.contains('✅') && emoji.contains('❌'), "{emoji}");
        assert!(!emoji.contains('✓'), "{emoji}");
        // The second machine's mark starts under its header.
        let header = emoji.lines().next().unwrap();
        let at = UnicodeWidthStr::width(&header[..header.find("desktop").unwrap()]);
        let row = emoji.lines().find(|l| l.starts_with("syncthing ")).unwrap();
        let second = row.match_indices('✅').nth(1).map(|(i, _)| i).unwrap();
        assert_eq!(UnicodeWidthStr::width(&row[..second]), at, "\n{emoji}");
    }

    #[test]
    fn structured_rows_for_json() {
        let (laptop, desktop) = design_states();
        let table = build(
            vec![
                ("laptop".into(), Some(laptop)),
                ("desktop".into(), Some(desktop)),
            ],
            1000,
        );
        let sections: Vec<Section> = table.rows.iter().map(|r| r.section).collect();
        assert_eq!(
            sections,
            [
                Section::Transport,
                Section::Logins,
                Section::Logins,
                Section::Logins,
                Section::Tools,
                Section::Versions,
                Section::Other,
                Section::Other
            ]
        );
        let version = &table.rows[5];
        assert!(version.drift);
        assert_eq!(version.cells[0].mark, Mark::None);
        assert_eq!(version.cells[1].mark, Mark::Warn);
        let json = serde_json::to_value(&table).unwrap();
        assert_eq!(json["columns"][1]["machine"], "desktop");
        assert_eq!(json["rows"][2]["context"], "/h/src/acme");
        assert_eq!(json["rows"][2]["cells"][1]["mark"], "fail");
        assert_eq!(
            json["rows"][2]["cells"][1]["hint"],
            "on desktop: roam login glab"
        );
    }

    #[test]
    fn missing_and_old_state_files_show_as_unknown_with_their_age() {
        let (laptop, mut desktop) = design_states();
        desktop.updated = 1000 - 9 * 86400;
        let mut laptop = laptop;
        laptop.updated = 1000;
        let table = build(
            vec![
                ("laptop".into(), Some(laptop)),
                ("desktop".into(), Some(desktop)),
                ("mini".into(), None),
            ],
            1000,
        );
        assert_eq!(table.columns[1].status, ColumnStatus::Stale);
        assert_eq!(table.columns[1].age_secs, Some(9 * 86400));
        assert_eq!(table.columns[2].status, ColumnStatus::Missing);
        assert!(table.rows.iter().all(|r| r.cells[1].mark == Mark::Unknown
            && r.cells[2].mark == Mark::Unknown
            && r.cells[1].hint.is_none()));
        // A stale machine's values do not count as drift.
        assert!(table.rows.iter().all(|r| !r.drift));
        let text = table.render(&RenderOptions::default());
        let header = text.lines().next().unwrap();
        assert!(header.contains("desktop (9d old)") && header.contains("mini (no state)"));
        assert!(text.contains("desktop: last reported 9d ago. On desktop: roam doctor"));
        assert!(text.contains("mini: no state file yet. On mini: roam doctor"));
        assert!(text.lines().nth(1).unwrap().ends_with("?"));
    }

    #[test]
    fn contexts_with_the_same_folder_name_get_longer_names() {
        let mut laptop = state("laptop", 10);
        laptop.logins.insert("/h/work/api#gh".into(), true);
        laptop.logins.insert("/h/oss/api#gh".into(), false);
        laptop.logins.insert("/h#gh".into(), true);
        laptop.checks.insert(
            "login:/h/oss/api#gh".into(),
            check(false, "gh is not installed", None),
        );
        let table = build(vec![("laptop".into(), Some(laptop))], 10);
        let groups: Vec<&str> = table.rows.iter().map(|r| r.group.as_str()).collect();
        assert_eq!(groups, ["~", "oss/api", "work/api"]);
        // This machine's hints have no prefix; a check that explains the
        // failure replaces the login hint.
        assert_eq!(table.rows[1].cells[0].text, "gh is not installed");
        assert_eq!(table.rows[1].cells[0].hint, None);
    }

    #[test]
    fn versions_that_cannot_be_ordered_mark_the_other_machine() {
        let mut laptop = state("laptop", 10);
        let mut desktop = state("desktop", 10);
        laptop.versions.insert("codex".into(), "nightly-a".into());
        desktop.versions.insert("codex".into(), "nightly-b".into());
        let table = build(
            vec![
                ("laptop".into(), Some(laptop)),
                ("desktop".into(), Some(desktop)),
            ],
            10,
        );
        assert!(table.rows[0].drift);
        assert_eq!(table.rows[0].cells[0].mark, Mark::None);
        assert_eq!(table.rows[0].cells[1].mark, Mark::Warn);
    }

    #[test]
    fn per_tool_checks_share_one_row_per_context() {
        let mut laptop = state("laptop", 10);
        laptop.checks.insert(
            "secrets:/h/acme#gh".into(),
            check(false, "plain-text credentials in hosts.yml:2", None),
        );
        laptop
            .checks
            .insert("secrets:/h/acme#glab".into(), check(true, "", None));
        laptop.checks.insert(
            "retention:/h/acme#claude".into(),
            check(true, "30d (default)", None),
        );
        laptop
            .checks
            .insert("some.new-check".into(), check(false, "odd", None));
        let table = build(vec![("laptop".into(), Some(laptop))], 10);
        let rows: Vec<(String, String, Mark, String)> = table
            .rows
            .iter()
            .map(|r| {
                (
                    r.group.clone(),
                    r.label.clone(),
                    r.cells[0].mark,
                    r.cells[0].text.clone(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("".into(), "some.new-check".into(), Mark::Fail, "odd".into()),
                (
                    "acme".into(),
                    "plain-text secrets".into(),
                    Mark::Warn,
                    "gh: plain-text credentials in hosts.yml:2".into()
                ),
                (
                    "acme".into(),
                    "transcript retention".into(),
                    Mark::Ok,
                    "30d (default)".into()
                ),
            ]
        );
    }
}

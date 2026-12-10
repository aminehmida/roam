//! A small hand-written argument parser: flags anywhere before `--`,
//! `--name value` or `--name=value`, positionals in order.

use crate::util::{Result, usage};
use std::ffi::OsString;

pub struct Args {
    items: Vec<OsString>,
}

impl Args {
    pub fn new(items: Vec<OsString>) -> Args {
        Args { items }
    }

    fn text(item: &OsString) -> String {
        item.to_string_lossy().into_owned()
    }

    /// Index of the first `--`, or the end.
    fn end(&self) -> usize {
        self.items
            .iter()
            .position(|i| i == "--")
            .unwrap_or(self.items.len())
    }

    /// Remove every occurrence of a boolean flag; true if one was there.
    pub fn flag(&mut self, names: &[&str]) -> bool {
        let mut found = false;
        let mut i = 0;
        while i < self.end() {
            if names.iter().any(|n| self.items[i] == **n) {
                self.items.remove(i);
                found = true;
            } else {
                i += 1;
            }
        }
        found
    }

    /// Remove `--name value` / `--name=value`; the last one wins.
    pub fn value(&mut self, name: &str) -> Result<Option<String>> {
        Ok(self.values(name)?.pop())
    }

    /// Every `--name value` / `--name=value`, in order.
    pub fn values(&mut self, name: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let prefix = format!("{name}=");
        let mut i = 0;
        while i < self.end() {
            let item = Self::text(&self.items[i]);
            if item == name {
                if i + 1 >= self.end() {
                    return Err(usage(format!("{name} needs a value")));
                }
                self.items.remove(i);
                out.push(Self::text(&self.items.remove(i)));
            } else if let Some(value) = item.strip_prefix(&prefix) {
                out.push(value.to_string());
                self.items.remove(i);
            } else {
                i += 1;
            }
        }
        Ok(out)
    }

    /// `--name a b c` (values until the next `-` word) and `--name=a`,
    /// possibly repeated.
    pub fn multi(&mut self, name: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let prefix = format!("{name}=");
        let mut i = 0;
        while i < self.end() {
            let item = Self::text(&self.items[i]);
            if item == name {
                self.items.remove(i);
                let before = out.len();
                while i < self.end() && !Self::text(&self.items[i]).starts_with('-') {
                    out.push(Self::text(&self.items.remove(i)));
                }
                if out.len() == before {
                    return Err(usage(format!("{name} needs a value")));
                }
            } else if let Some(value) = item.strip_prefix(&prefix) {
                out.push(value.to_string());
                self.items.remove(i);
            } else {
                i += 1;
            }
        }
        Ok(out)
    }

    /// Whether the first item is one of `names` (for commands whose later
    /// arguments belong to another program).
    pub fn first_is(&self, names: &[&str]) -> bool {
        self.items
            .first()
            .is_some_and(|i| names.iter().any(|n| i == *n))
    }

    /// The next positional argument.
    pub fn next(&mut self) -> Option<String> {
        if self.items.first().is_some_and(|i| i == "--") {
            self.items.remove(0);
        }
        (!self.items.is_empty()).then(|| Self::text(&self.items.remove(0)))
    }

    /// The next positional, or a usage error naming it.
    pub fn need(&mut self, what: &str) -> Result<String> {
        self.next().ok_or_else(|| usage(format!("missing {what}")))
    }

    /// Everything left, as given (for commands run on roam's behalf).
    pub fn rest_raw(&mut self) -> Vec<OsString> {
        if self.items.first().is_some_and(|i| i == "--") {
            self.items.remove(0);
        }
        std::mem::take(&mut self.items)
    }

    /// Fail on anything left over.
    pub fn finish(self) -> Result<()> {
        match self.items.first() {
            None => Ok(()),
            Some(item) => {
                let item = Self::text(item);
                if item.starts_with('-') {
                    Err(usage(format!("unknown option {item}")))
                } else {
                    Err(usage(format!("unexpected argument {item:?}")))
                }
            }
        }
    }
}

use std::collections::BTreeMap;

use super::scripts::has_our_mark;
use super::{Files, Machine, Plan, Step};
use crate::agent::Os;

impl Machine {
    /// A path below a folder there. The parts of `rest` have `/` between them.
    pub(super) fn join(&self, folder: &str, rest: &str) -> String {
        let (separator, ends) = match self.os {
            Os::Windows => ("\\", folder.ends_with(['/', '\\'])),
            _ => ("/", folder.ends_with('/')),
        };
        let rest = rest.replace('/', separator);
        if ends { format!("{folder}{rest}") } else { format!("{folder}{separator}{rest}") }
    }
}

/// The files of a machine as they will be when the plan is done.
pub(super) struct Draft<'a> {
    pub machine: &'a Machine,
    files: &'a dyn Files,
    changed: BTreeMap<String, Option<Vec<u8>>>,
    plan: Plan,
}

impl<'a> Draft<'a> {
    pub fn new(machine: &'a Machine, files: &'a dyn Files) -> Self {
        Self { machine, files, changed: BTreeMap::new(), plan: Plan::default() }
    }

    /// Another plan for the same machine.
    pub fn again(&self) -> Self {
        Self::new(self.machine, self.files)
    }

    pub fn is_folder(&self, path: &str) -> Result<bool, String> {
        self.files.is_folder(path)
    }

    pub fn exists(&self, path: &str) -> Result<bool, String> {
        Ok(self.bytes(path)?.is_some())
    }

    fn bytes(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        match self.changed.get(path) {
            Some(bytes) => Ok(bytes.clone()),
            None => self.files.read(path),
        }
    }

    pub fn text(&self, path: &str) -> Result<Option<String>, String> {
        self.bytes(path)?.map(String::from_utf8).transpose().map_err(|_| format!("{path} is not UTF-8"))
    }

    /// Whether the file at a path of ours is ours too, or there is none. An empty one has nothing to
    /// lose.
    pub fn is_ours(&self, path: &str) -> Result<bool, String> {
        Ok(self.bytes(path)?.is_none_or(|bytes| bytes.is_empty() || has_our_mark(&bytes)))
    }

    /// Writes a file that is ours, unless a person has another one there.
    pub fn put(&mut self, path: &str, text: &str, program: bool) -> Result<(), String> {
        if !self.is_ours(path)? {
            return Err(format!("{path} is not a file of apollo: move it away, then install again"));
        }
        self.changed.insert(path.to_owned(), Some(text.into()));
        self.plan.steps.push(Step::Put { path: path.to_owned(), bytes: text.into(), program });
        Ok(())
    }

    /// Changes a file of the person, unless it has this text already.
    pub fn change(&mut self, path: &str, after: String) -> Result<bool, String> {
        let before = self.bytes(path)?;
        if before.as_deref() == Some(after.as_bytes()) {
            return Ok(false);
        }
        self.changed.insert(path.to_owned(), Some(after.clone().into()));
        self.plan.steps.push(Step::Change { path: path.to_owned(), before, after: after.into() });
        Ok(true)
    }

    /// Removes a file that is ours. Whether there was one.
    pub fn remove(&mut self, path: &str) -> Result<bool, String> {
        if !self.is_ours(path)? {
            return Ok(false);
        }
        self.remove_settings(path)
    }

    /// Removes a file with settings, when nothing of a person is in it.
    pub fn remove_settings(&mut self, path: &str) -> Result<bool, String> {
        let there = self.exists(path)?;
        if there {
            self.changed.insert(path.to_owned(), None);
            self.plan.steps.push(Step::Remove { path: path.to_owned() });
        }
        Ok(there)
    }

    pub fn remove_folder(&mut self, path: &str) {
        self.plan.steps.push(Step::RemoveFolder { path: path.to_owned() });
    }

    pub fn say(&mut self, line: String) {
        self.plan.say.push(line);
    }

    pub fn trouble(&mut self, why: String) {
        self.plan.trouble.push(why);
    }

    pub fn done(self) -> Plan {
        self.plan
    }
}

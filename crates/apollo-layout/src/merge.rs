//! A whole tab goes into another tab.

use crate::intent::{Made, Refused, What, not_found, part};
use crate::layout::{Extra, Layout, Split, Tree};

impl Layout {
    /// The tab, and the pane in it beside which something goes. `None`: beside all of it.
    pub(crate) fn target(&mut self, into: &What) -> Result<(String, Option<String>), Refused> {
        match into {
            What::Tab(tab) => Ok((self.tab_mut(tab)?.id.clone(), None)),
            What::Pane(pane) => {
                let pane = self.resolve(pane).to_owned();
                Ok((self.tab_of_pane(&pane)?.id.clone(), Some(pane)))
            }
            What::Workspace(_) | What::Detached(_) => Err(Refused::Invalid("a tab goes into a tab".into())),
        }
    }

    /// The tab becomes one side of a new split, with its own splits as they are. Its name goes. A tab
    /// with one pane gives that one the name: core calls an agent alone in a tab after the tab.
    pub(crate) fn merge_tab(
        &mut self,
        id: &str,
        into: &What,
        (split, ratio, before): (Split, f32, bool),
        made: &mut Made,
    ) -> Result<(), Refused> {
        let ratio = part(ratio)?;
        let (target, beside) = self.target(into)?;
        if target == id {
            return Err(Refused::Invalid("a tab can't go into itself".into()));
        }
        let home = self.space_of_tab(id)?;
        let (from, cwd) = (home.id.clone(), home.cwd.clone());
        let at = home.tabs.iter().position(|tab| tab.id == id).ok_or_else(|| not_found(id))?;
        let mut tab = home.tabs.remove(at);
        self.workspaces.retain(|space| !space.tabs.is_empty());
        let given = tab.name.take().filter(|name| !tab.automatic && !name.is_empty());
        if tab.panes.len() == 1
            && let (Some(name), Some(pane)) = (given, tab.panes.values_mut().next())
            && pane.label.as_deref().is_none_or(str::is_empty)
        {
            pane.label = Some(name);
        }
        let to = self.space_of_tab(&target)?;
        let mut moved = Vec::new();
        if to.id != from {
            let order: Vec<String> = tab.layout.panes().into_iter().map(str::to_owned).collect();
            for old in order {
                let Some(mut pane) = tab.panes.remove(&old) else {
                    continue;
                };
                let new = to.take_pane_id();
                pane.cwd.get_or_insert_with(|| cwd.clone());
                pane.number = 0;
                tab.layout.exchange(&old, &new);
                tab.panes.insert(new.clone(), pane);
                moved.push((old, new));
            }
        }
        let first = tab.layout.panes().first().map(|pane| (*pane).to_owned());
        let target = self.tab_mut(&target)?;
        target.layout.put_tree(beside.as_deref(), &mut Some(tab.layout), split, ratio, before);
        target.panes.append(&mut tab.panes);
        for (old, new) in moved {
            self.add_moved(old, new);
        }
        if let Some(pane) = first {
            self.name_places(&pane, made);
        }
        Ok(())
    }
}

impl Tree {
    /// Puts `tree` beside this pane, or beside all of this tree.
    pub(crate) fn put_tree(
        &mut self,
        pane: Option<&str>,
        tree: &mut Option<Self>,
        split: Split,
        ratio: f32,
        before: bool,
    ) {
        match self {
            Self::Split { first, second, .. } if pane.is_some() => {
                first.put_tree(pane, tree, split, ratio, before);
                second.put_tree(pane, tree, split, ratio, before);
            }
            Self::Pane { pane: here, .. } if pane.is_some_and(|pane| pane != here) => {}
            _ => {
                let Some(new) = tree.take().map(Box::new) else {
                    return;
                };
                let old = Box::new(std::mem::replace(self, Self::leaf(String::new())));
                let (first, second) = if before { (new, old) } else { (old, new) };
                *self = Self::Split { split, ratio, first, second, extra: Extra::new() };
            }
        }
    }
}

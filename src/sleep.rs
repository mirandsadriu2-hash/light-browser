//! Decides which background tabs rest, freeze or unload. No Windows calls here.

/// Seconds after leaving a tab, and how many tabs may stay loaded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timing {
    pub rest: u64,
    pub freeze: u64,
    pub sleep: u64,
    pub max_loaded: usize,
}

impl Default for Timing {
    fn default() -> Self {
        Timing { rest: 10, freeze: 60, sleep: 300, max_loaded: 3 }
    }
}

/// Even over the limit, a tab stays this long so quick switching back is instant.
const GRACE: u64 = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Stage {
    #[default]
    Awake,
    Resting,
    Frozen,
}

/// A loaded tab.
#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub id: u64,
    pub stage: Stage,
    pub idle: u64,
    /// Leave it running: on screen, pinned, playing audio, downloading, in a call.
    pub busy: bool,
    /// May freeze, but unloading would lose something typed.
    pub unsaved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Rest,
    /// Always comes before `Unload`: the engine refuses to freeze pages that are in use.
    Freeze,
    Unload,
}

pub fn plan(tabs: &[Info], t: Timing, low_memory: bool) -> Vec<(u64, Action)> {
    let mut idle: Vec<&Info> = tabs.iter().filter(|i| !i.busy).collect();
    idle.sort_by_key(|i| std::cmp::Reverse(i.idle));

    let mut over = tabs.len().saturating_sub(t.max_loaded.max(1));
    if low_memory {
        over = over.max(1);
    }
    let mut actions = Vec::new();
    for i in idle {
        let mut unload = !i.unsaved && i.idle >= t.sleep;
        if !i.unsaved && over > 0 && i.idle >= GRACE.min(t.sleep) {
            unload = true;
        }
        if unload {
            over = over.saturating_sub(1);
        }
        let action = match i.stage {
            Stage::Frozen if unload => Action::Unload,
            Stage::Frozen => continue,
            _ if unload || i.idle >= t.freeze => Action::Freeze,
            Stage::Awake if i.idle >= t.rest => Action::Rest,
            _ => continue,
        };
        actions.push((i.id, action));
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: u64, stage: Stage, idle: u64) -> Info {
        Info { id, stage, idle, busy: false, unsaved: false }
    }
    fn active(id: u64) -> Info {
        Info { busy: true, ..tab(id, Stage::Awake, 0) }
    }

    #[test]
    fn stages_follow_the_clock() {
        let t = Timing::default();
        let at = |stage, idle| plan(&[active(1), tab(2, stage, idle)], t, false);
        assert_eq!(at(Stage::Awake, 9), []);
        assert_eq!(at(Stage::Awake, 10), [(2, Action::Rest)]);
        assert_eq!(at(Stage::Resting, 59), []);
        assert_eq!(at(Stage::Resting, 60), [(2, Action::Freeze)]);
        assert_eq!(at(Stage::Frozen, 299), []);
        assert_eq!(at(Stage::Frozen, 300), [(2, Action::Unload)]);
    }

    #[test]
    fn nothing_unloads_without_freezing_first() {
        assert_eq!(plan(&[tab(1, Stage::Awake, 9999)], Timing::default(), false), [(1, Action::Freeze)]);
    }

    #[test]
    fn too_many_tabs_unloads_the_oldest() {
        let tabs = [
            active(1), tab(2, Stage::Frozen, 20), tab(3, Stage::Frozen, 50),
            tab(4, Stage::Frozen, 40), tab(5, Stage::Awake, 5),
        ];
        assert_eq!(plan(&tabs, Timing::default(), false), [(3, Action::Unload), (4, Action::Unload)]);
    }

    #[test]
    fn busy_and_unsaved_tabs_are_safe() {
        let busy = Info { busy: true, ..tab(1, Stage::Awake, 9999) };
        let unsaved = Info { unsaved: true, ..tab(2, Stage::Frozen, 9999) };
        let t = Timing { max_loaded: 1, ..Timing::default() };
        assert_eq!(plan(&[busy, unsaved], t, true), []);
        let unsaved = Info { stage: Stage::Resting, ..unsaved };
        assert_eq!(plan(&[busy, unsaved], t, true), [(2, Action::Freeze)]);
    }

    #[test]
    fn low_memory_unloads_early() {
        let tabs = [active(1), tab(2, Stage::Frozen, 20), tab(3, Stage::Frozen, 16)];
        assert_eq!(plan(&tabs, Timing::default(), false), []);
        assert_eq!(plan(&tabs, Timing::default(), true), [(2, Action::Unload)]);
    }
}

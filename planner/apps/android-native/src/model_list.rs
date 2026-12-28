//! Only model metadata. No tokens, messages, attachments or user prompts.
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_AGE: u64 = 24 * 60 * 60;
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct ModelList {
    owner: String,
    fetched: u64,
    pub entries: Vec<(String, String)>,
    selected: String,
}
impl ModelList {
    #[cfg(target_os = "android")]
    pub fn account(&self) -> &str {
        &self.owner
    }
    pub fn decode(data: &str, owner: &str) -> Option<Self> {
        let list: Self = serde_json::from_str(data).ok()?;
        if owner.is_empty()
            || list.owner != owner
            || list.entries.is_empty()
            || list
                .entries
                .iter()
                .any(|(id, name)| id.trim().is_empty() || name.trim().is_empty())
        {
            return None;
        }
        Some(list)
    }
    pub fn fresh(&self) -> bool {
        self.fresh_at(now())
    }
    fn fresh_at(&self, at: u64) -> bool {
        !self.entries.is_empty()
            && at
                .checked_sub(self.fetched)
                .is_some_and(|age| age < MAX_AGE)
    }
    pub fn index(&self) -> usize {
        self.entries
            .iter()
            .position(|(id, _)| id == &self.selected)
            .unwrap_or(0)
    }
    pub fn current(&self) -> Option<&(String, String)> {
        self.entries.get(self.index())
    }
    pub fn select(&mut self, index: usize) -> bool {
        let Some((id, _)) = self.entries.get(index) else {
            return false;
        };
        self.selected.clone_from(id);
        true
    }
    pub fn update(&mut self, owner: String, entries: Vec<(String, String)>) {
        if self.owner != owner {
            self.selected.clear();
        }
        self.owner = owner;
        self.entries = entries;
        self.fetched = now();
        self.select(self.index());
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn entries() -> Vec<(String, String)> {
        vec![("a".into(), "A".into()), ("b".into(), "B".into())]
    }
    #[test]
    fn restore_only_for_active_owner_and_valid_data() {
        let mut list = ModelList::default();
        assert!(!list.fresh());
        list.update("first".into(), entries());
        assert!(list.fresh());
        assert!(list.select(1));
        assert!(!list.select(7));
        let json = serde_json::to_string(&list).unwrap();
        assert_eq!(
            ModelList::decode(&json, "first")
                .unwrap()
                .current()
                .unwrap()
                .0,
            "b"
        );
        assert!(ModelList::decode(&json, "second").is_none());
        assert!(ModelList::decode("broken", "first").is_none());
        assert!(ModelList::decode(&json, "").is_none());
    }
    #[test]
    fn refresh_matches_ids_and_replaces_missing_choices() {
        let mut list = ModelList::default();
        list.update("one".into(), entries());
        list.select(1);
        let mut reordered = entries();
        reordered.reverse();
        reordered[0].1 = "New".into();
        list.update("one".into(), reordered);
        assert_eq!(list.current().unwrap().1, "New");
        list.update("one".into(), vec![entries()[0].clone()]);
        assert_eq!(list.current().unwrap().1, "A");
        list.update("one".into(), entries());
        list.select(1);
        list.update("two".into(), entries());
        assert_eq!(list.index(), 0);
    }
    #[test]
    fn choice_does_not_extend_cache_lifetime() {
        let mut list = ModelList::default();
        list.update("one".into(), entries());
        list.fetched = 123;
        list.select(1);
        assert!(list.fresh_at(123 + MAX_AGE - 1));
        assert!(!list.fresh_at(123 + MAX_AGE));
        assert!(!list.fresh_at(122));
        assert_eq!(list.index(), 1);
    }
}

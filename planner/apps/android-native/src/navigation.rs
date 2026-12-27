#[derive(Clone, Default)]
pub struct History<T> {
    entries: Vec<T>,
}

impl<T> History<T> {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push(&mut self, page: T) {
        self.entries.push(page);
    }

    pub fn pop(&mut self) -> Option<T> {
        self.entries.pop()
    }
}

#[cfg(test)]
mod tests {
    use super::History;

    #[test]
    fn opening_child_and_popping_twice_returns_to_inbox() {
        let mut history = History::default();
        let inbox = "Inbox";
        let parent = "Card(A)";

        history.push(inbox);
        history.push(parent);
        assert_eq!(history.pop(), Some(parent));
        assert_eq!(history.pop(), Some(inbox));
        assert_eq!(history.pop(), None);
    }

    #[test]
    fn restoring_a_position_does_not_consume_the_history_on_failed_render() {
        let mut history = History::default();
        history.push(("Inbox", 40, 530));
        history.push(("Card", 0, 123));
        let mut pending = history.clone();
        assert_eq!(pending.pop(), Some(("Card", 0, 123)));
        assert_eq!(history.pop(), Some(("Card", 0, 123)));
        assert_eq!(history.pop(), Some(("Inbox", 40, 530)));
        assert!(history.is_empty());
    }

    #[test]
    fn saving_new_child_pops_to_parent_then_inbox() {
        let mut history = History::default();
        let inbox = "Inbox";
        let parent = "Card(A)";

        history.push(inbox);
        history.push(parent);
        assert_eq!(history.pop(), Some(parent));
        assert_eq!(history.pop(), Some(inbox));
    }
}

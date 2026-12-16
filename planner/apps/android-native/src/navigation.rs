#[derive(Clone, Default)]
pub struct History<T> {
    entries: Vec<T>,
}

impl<T> History<T> {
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

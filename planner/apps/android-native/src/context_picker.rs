//! Local filtering is deliberately separate from Draft. Neither a query nor
//! unchecked results are part of a turn or a model request.
use crate::conversation::Item;
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Section {
    #[default]
    All,
    Days,
    Tasks,
    Notes,
    Picked,
}

#[derive(Default)]
pub struct Filter {
    pub section: Section,
    pub query: String,
}
fn fold(s: &str) -> String {
    s.to_lowercase().replace('ё', "е")
}
impl Filter {
    pub fn matches<'a>(&self, list: &'a [Item], picked: &[Item]) -> Vec<&'a Item> {
        let phrase = fold(&self.query);
        let words: Vec<_> = phrase.split_whitespace().collect();
        list.iter()
            .filter(|item| {
                let category = if item.key.starts_with("day-") {
                    Section::Days
                } else if item.key.starts_with("task-") || item.key.starts_with("block-") {
                    Section::Tasks
                } else {
                    Section::Notes
                };
                let show = match self.section {
                    Section::All => true,
                    Section::Picked => picked.contains(item),
                    section => section == category,
                };
                show && (words.is_empty() || {
                    let line = fold(&item.text);
                    words.iter().all(|word| line.contains(word))
                })
            })
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn item(key: &str, text: &str) -> Item {
        Item {
            key: key.into(),
            title: text.into(),
            text: text.into(),
            targets: vec![],
        }
    }
    #[test]
    fn search_is_private_matches_russian_and_keeps_selected_from_other_pages() {
        let mut all = vec![
            item("day-123", "Завтра, отчёт"),
            item("book", "План на месяц"),
            item("block-1", "28.12.2026 в 09:30 · Отчёт от коллег"),
        ];
        all.extend((1..=5201).map(|n| item(&format!("task-{n}"), &format!("Перенос №{n}"))));
        let picked = vec![all[1].clone(), all.last().unwrap().clone()];
        let mut f = Filter {
            section: Section::Tasks,
            query: " ОТЧЕТ   28.12 ".into(),
        };
        assert_eq!(f.matches(&all, &picked), vec![&all[2]]);
        f.query = "№5201".into();
        assert_eq!(f.matches(&all, &picked), vec![all.last().unwrap()]);
        f.section = Section::Picked;
        f.query.clear();
        assert_eq!(f.matches(&all, &picked), vec![&all[1], all.last().unwrap()]);
        f.section = Section::Notes;
        assert_eq!(f.matches(&all, &picked), vec![&all[1]]);
        f.section = Section::Days;
        assert_eq!(f.matches(&all, &picked), vec![&all[0]]);
    }
}

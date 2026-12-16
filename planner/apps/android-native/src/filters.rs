// The default list is not a flattened tree. Search intentionally includes
// completed and nested cards so a completed parent cannot hide work.
pub fn matches(
    query: &str,
    archive: bool,
    done: bool,
    nested: bool,
    title: &str,
    note: &str,
) -> bool {
    if query.is_empty() {
        return if archive { done } else { !done && !nested };
    }
    title.to_lowercase().contains(query) || note.to_lowercase().contains(query)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inbox_excludes_closed_and_nested_but_search_finds_both() {
        for (done, nested) in [(true, true), (false, true), (true, false), (false, false)] {
            assert_eq!(
                matches("", false, done, nested, "Задача", ""),
                !done && !nested
            );
            assert_eq!(matches("", true, done, nested, "Задача", ""), done);
            assert!(matches("задач", false, done, nested, "Задача", ""));
            assert!(matches(
                "смет",
                false,
                done,
                nested,
                "Дача",
                "Проверить СМЕТУ"
            ));
            assert!(!matches("смет", false, done, nested, "Дача", "Купить"));
        }
    }
}

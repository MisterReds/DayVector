//! Web actions are derived from a note and never written back into it.
use std::collections::HashSet;
use url::{Position, Url};

pub const PAGE_SIZE: usize = 3;

pub fn next_caption(offset: usize, total: usize) -> Option<String> {
    if total <= PAGE_SIZE {
        return None;
    }
    let next = offset + PAGE_SIZE;
    Some(if next >= total {
        "К первым ссылкам".to_owned()
    } else if next + 1 == total {
        format!("Ещё одна ссылка · {total} из {total}")
    } else {
        format!(
            "Ещё ссылки · {}–{} из {total}",
            next + 1,
            (next + PAGE_SIZE).min(total)
        )
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteLink {
    pub url: String,
    pub caption: String,
}

fn label_before(prefix: &str) -> Option<&str> {
    let title = prefix.strip_suffix("](")?.rsplit_once('[')?.1.trim();
    (!title.is_empty()
        && title.chars().count() <= 48
        && !title.chars().any(|c| {
            c.is_control() || matches!(c,'['|']'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        }))
    .then_some(title)
}

// Stop at Markdown delimiters, but preserve balanced parentheses in paths.
fn token(input: &str) -> &str {
    let (mut parens, mut brackets) = (0, 0);
    let end = input
        .char_indices()
        .find_map(|(i, c)| {
            if c.is_whitespace() || c.is_control() {
                return Some(i);
            }
            match c {
                '(' => parens += 1,
                ')' if parens > 0 => parens -= 1,
                '[' => brackets += 1,
                ']' if brackets > 0 => brackets -= 1,
                ')' | ']' | '<' | '>' | '"' | '\'' | '«' | '»' | '“' | '”' | '`' | '|' => {
                    return Some(i)
                }
                _ => (),
            }
            None
        })
        .unwrap_or(input.len());
    input[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', '…', '*'])
}

pub fn extract(note: &str) -> Vec<NoteLink> {
    let lower = note.to_ascii_lowercase();
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    let mut next = 0;
    // ASCII-only case conversion keeps indices aligned with the original.
    for (start, _) in lower.match_indices("http") {
        if start < next
            || !(lower[start..].starts_with("https://") || lower[start..].starts_with("http://"))
        {
            continue;
        }
        let prefix = &note[..start];
        if prefix.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '/' | '@' | '\\')) {
            continue;
        }
        let raw = token(&note[start..]);
        next = start + raw.len();
        if raw.contains('\\') || raw.len() > 8192 {
            continue;
        }
        let Ok(url) = Url::parse(raw) else { continue };
        if !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || !matches!(url.scheme(), "https" | "http")
            || !seen.insert(url.as_str().to_owned())
        {
            continue;
        }
        let origin = &url[Position::BeforeHost..Position::AfterPort];
        let scheme = if url.scheme() == "http" {
            "http://"
        } else {
            ""
        };
        let text = match label_before(prefix) {
            Some(title) => format!("{title} · {scheme}{origin}"),
            None => {
                let path = url.path().trim_end_matches('/');
                let short: String = path.chars().take(40).collect();
                let more = if short.len() < path.len() { "…" } else { "" };
                format!("{scheme}{origin}{short}{more}")
            }
        };
        links.push(NoteLink {
            url: url.into(),
            caption: format!("↗  {text}"),
        });
    }
    links
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn link_pages_distinguish_a_single_remaining_item_from_a_range() {
        assert_eq!(next_caption(0, 3), None);
        assert_eq!(next_caption(0, 4).unwrap(), "Ещё одна ссылка · 4 из 4");
        assert_eq!(next_caption(0, 5).unwrap(), "Ещё ссылки · 4–5 из 5");
        assert_eq!(next_caption(0, 7).unwrap(), "Ещё ссылки · 4–6 из 7");
        assert_eq!(next_caption(3, 7).unwrap(), "Ещё одна ссылка · 7 из 7");
        assert_eq!(next_caption(6, 7).unwrap(), "К первым ссылкам");
    }

    #[test]
    fn one_link_is_not_a_second_copy_of_the_note() {
        let links =
            extract("Проверить данные [QA](https://example.org)\nИ снова https://EXAMPLE.org/.");
        assert_eq!(
            links,
            vec![NoteLink {
                url: "https://example.org/".into(),
                caption: "↗  QA · example.org".into()
            }]
        );
        assert!(extract("Проверить данные").is_empty());
    }
    #[test]
    fn punctuation_and_queries_preserve_the_actual_destination() {
        let found=extract("«https://example.org/price», [Смета](HTTPS://example.org/a_(b)?n=1&b=2#top). http://example.org:8010/new!");
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].url, "https://example.org/price");
        assert_eq!(found[1].url, "https://example.org/a_(b)?n=1&b=2#top");
        assert_eq!(found[2].caption, "↗  http://example.org:8010/new");
        assert!(!found[1].caption.contains("n=1"));
    }
    #[test]
    fn only_explicit_web_addresses_and_visible_host_names() {
        assert!(
            extract("файл file:///tmp/a.md content://docs/1 mailto:foo@example.org").is_empty()
        );
        assert!(
            extract("[нет](https://) https://guest:pw@example.org nothttps://example.org/")
                .is_empty()
        );
        assert!(extract(r"https://host\path").is_empty());
        let links = extract("[другой.сайт](https://example.org/1) и https://example.org/2");
        assert_eq!(links.len(), 2);
        assert!(links[0].caption.ends_with(" · example.org"));
        assert_eq!(links[1].caption, "↗  example.org/2");
        let raw = "[скрыть\u{202e}адрес](https://example.org)";
        assert_eq!(extract(raw)[0].caption, "↗  example.org");
    }
}

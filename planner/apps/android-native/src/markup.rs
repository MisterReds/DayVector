//! Bounded Markdown subset for native selectable text. No HTML, remote
//! resources or clickable intents. Android positions are UTF-16 code units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Strong,
    Emphasis,
    Code,
    Heading,
    Quote,
    Strike,
    Accent,
}
#[derive(Debug, Default)]
pub struct Rich {
    pub text: String,
    pub spans: Vec<(i32, i32, Style)>,
    offset: i32,
}
impl Rich {
    fn push(&mut self, s: &str) {
        self.text.push_str(s);
        self.offset += s.encode_utf16().count() as i32;
    }
    fn span(&mut self, start: i32, style: Style) {
        if start < self.offset && self.spans.len() < 512 {
            self.spans.push((start, self.offset, style));
        }
    }
    fn marked(&mut self, text: &str, style: Style) {
        let start = self.offset;
        self.push(text);
        self.span(start, style);
    }
    fn inline(&mut self, s: &str, depth: usize) {
        if depth > 3 || self.spans.len() >= 512 {
            self.push(s);
            return;
        }
        let mut cursor = 0;
        let mut plain = 0;
        // Limit speculative scans on unmatched delimiters, e.g. a long
        // pasted filename containing thousands of underscores.
        let mut budget = s.len().saturating_mul(4) + 128;
        while cursor < s.len() && budget > 0 {
            let rest = &s[cursor..];
            let c = rest.chars().next().unwrap();
            let after = &rest[c.len_utf8()..];
            if c == '\\' && after.starts_with(['*', '_', '`', '~', '\\', '[', ']']) {
                self.push(&s[plain..cursor]);
                self.push(&after[..1]);
                cursor += 2;
                plain = cursor;
                continue;
            }
            if c == '[' {
                let mut length = rest.len().min(2304);
                while !rest.is_char_boundary(length) {
                    length -= 1;
                }
                let short = &rest[..length];
                budget = budget.saturating_sub(short.len());
                if let Some((label, right)) = short[1..].split_once("](") {
                    if let Some((addr, _)) = right.split_once(')') {
                        if !label.is_empty()
                            && !addr.chars().any(char::is_whitespace)
                            && url::Url::parse(addr).is_ok_and(|u| {
                                matches!(u.scheme(), "https" | "http")
                                    && u.username().is_empty()
                                    && u.password().is_none()
                            })
                        {
                            self.push(&s[plain..cursor]);
                            self.marked(label, Style::Accent);
                            if label != addr {
                                self.push(" (");
                                self.push(addr);
                                self.push(")");
                            }
                            cursor += label.len() + addr.len() + 4;
                            plain = cursor;
                            continue;
                        }
                    }
                }
            }
            if !matches!(c, '*' | '_' | '`' | '~')
                || c == '_'
                    && s[..cursor]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_alphanumeric)
            {
                cursor += c.len_utf8();
                continue;
            }
            let (delim, kind) = if rest.starts_with("**") {
                ("**", Style::Strong)
            } else if rest.starts_with("__") {
                ("__", Style::Strong)
            } else if rest.starts_with("~~") {
                ("~~", Style::Strike)
            } else if c == '`' {
                ("`", Style::Code)
            } else if c == '*' {
                ("*", Style::Emphasis)
            } else if c == '_' {
                ("_", Style::Emphasis)
            } else {
                cursor += 1;
                continue;
            };
            let inner = &rest[delim.len()..];
            if !inner.starts_with(char::is_whitespace) || kind == Style::Code {
                if let Some((mid, tail)) = inner.split_once(delim) {
                    budget = budget.saturating_sub(mid.len().max(1));
                    if !mid.is_empty()
                        && (kind == Style::Code || !mid.ends_with(char::is_whitespace))
                        && !mid.ends_with('\\')
                        && !(c == '_' && tail.starts_with(char::is_alphanumeric))
                    {
                        self.push(&s[plain..cursor]);
                        let start = self.offset;
                        if kind == Style::Code {
                            self.push(mid)
                        } else {
                            self.inline(mid, depth + 1);
                        }
                        self.span(start, kind);
                        cursor += mid.len() + delim.len() * 2;
                        plain = cursor;
                        continue;
                    }
                } else {
                    budget = budget.saturating_sub(inner.len());
                }
            }
            cursor += delim.len();
        }
        self.push(&s[plain..]);
    }
    fn line(&mut self, line: &str) {
        let t = line.trim_start();
        let hashes = t.bytes().take_while(|c| *c == b'#').count();
        if (1..=6).contains(&hashes) && t[hashes..].starts_with(' ') {
            let start = self.offset;
            self.inline(t[hashes..].trim(), 0);
            self.span(start, Style::Heading);
        } else if matches!(t.trim_end(), "---" | "***" | "___") {
            self.marked("────────", Style::Quote);
        } else if let Some(quote) = t.strip_prefix("> ") {
            let start = self.offset;
            self.push("│  ");
            self.inline(quote, 0);
            self.span(start, Style::Quote);
        } else if let Some(text) = t
            .strip_prefix("- ")
            .or_else(|| t.strip_prefix("* "))
            .or_else(|| t.strip_prefix("+ "))
        {
            self.push(&line[..line.len() - t.len()]);
            let (mark, body) = if let Some(body) = text.strip_prefix("[ ] ") {
                ("☐  ", body)
            } else if let Some(body) = text
                .strip_prefix("[x] ")
                .or_else(|| text.strip_prefix("[X] "))
            {
                ("✓  ", body)
            } else {
                ("•  ", text)
            };
            self.marked(mark, Style::Accent);
            self.inline(body, 0);
        } else {
            self.inline(line, 0);
        }
    }
}
fn cells(line: &str) -> Option<Vec<&str>> {
    if line.contains("\\|") || !line.contains('|') {
        return None;
    }
    let line = line.trim().strip_prefix('|').unwrap_or(line.trim());
    let fields = line
        .strip_suffix('|')
        .unwrap_or(line)
        .split('|')
        .map(str::trim)
        .take(13)
        .collect::<Vec<_>>();
    (2..=12).contains(&fields.len()).then_some(fields)
}
fn table(header: &str, rule: &str) -> Option<Vec<String>> {
    let headings = cells(header)?;
    let separator = cells(rule)?;
    if headings.len() != separator.len()
        || !separator.iter().all(|s| {
            let row = s.trim_matches(':');
            row.len() >= 3 && row.bytes().all(|c| c == b'-')
        })
        || headings.iter().any(|s| s.is_empty() || s.len() > 100)
    {
        return None;
    }
    Some(headings.into_iter().map(str::to_owned).collect())
}
pub fn render(raw: &str) -> Rich {
    let mut rich = Rich::default();
    let mut lines = raw.lines().peekable();
    let mut fence = None;
    let mut first = true;
    while let Some(line) = lines.next() {
        let trim = line.trim_start();
        if let Some(mark) = fence {
            if trim.trim_end() == mark {
                fence = None;
                continue;
            }
            if !first {
                rich.push("\n");
            }
            first = false;
            rich.marked(line, Style::Code);
            continue;
        }
        if trim.starts_with("```") || trim.starts_with("~~~") {
            let mark = &trim[..3];
            if !trim[3..].contains(mark) {
                fence = Some(mark);
                continue;
            }
        }
        if !first {
            rich.push("\n");
        }
        first = false;
        // Narrow Android screens use stacked, labeled cells, with no horizontal
        // scrolling. Never multiply a long table header without a byte bound.
        if let Some(headings) = lines.peek().and_then(|rule| table(line, rule)) {
            lines.next();
            let mut row = 0;
            while let Some(c) = lines
                .peek()
                .and_then(|s| cells(s))
                .filter(|c| c.len() == headings.len())
            {
                if rich.text.len() >= raw.len().saturating_add(24000) {
                    break;
                }
                lines.next();
                if row > 0 {
                    rich.push("\n\n");
                }
                for (i, value) in c.iter().enumerate() {
                    if i > 0 {
                        rich.push("\n");
                    }
                    let begin = rich.offset;
                    rich.inline(&headings[i], 0);
                    rich.span(begin, Style::Strong);
                    rich.push(" · ");
                    rich.inline(value, 0);
                }
                row += 1;
            }
            if row == 0 {
                rich.line(line);
            }
        } else {
            rich.line(line);
        }
    }
    if rich.text.trim().is_empty() && !raw.trim().is_empty() {
        rich = Rich::default();
        rich.push(raw);
    }
    rich
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn phone_text_and_unicode_offsets() {
        let out = render("🕗 **План**\n- [x] Созвон\n- _Написать_ в `tasks_raw`\n> **Важно**");
        assert_eq!(
            out.text,
            "🕗 План\n✓  Созвон\n•  Написать в tasks_raw\n│  Важно"
        );
        assert_eq!(out.spans[0], (3, 7, Style::Strong));
        for (start, end, _) in out.spans {
            assert!(start < end && end as usize <= out.text.encode_utf16().count());
        }
        assert_eq!(
            render("**Сейчас база подключена для анализа.**").text,
            "Сейчас база подключена для анализа."
        );
    }
    #[test]
    fn code_and_addresses_are_inert_and_identifiers_survive() {
        let s=render("# Вывод\n```sql\nselect ** from t;\n```\n[сайт](https://example.org) и [нет](javascript:bad)\nmy_db_v2.zip **обрыв");
        assert_eq!(s.text,"Вывод\nselect ** from t;\nсайт (https://example.org) и [нет](javascript:bad)\nmy_db_v2.zip **обрыв");
        assert!(s.spans.iter().any(|(_, _, s)| *s == Style::Code));
        assert_eq!(render("2 * 3 * 4; a_b_c").text, "2 * 3 * 4; a_b_c");
    }
    #[test]
    fn table_stacks_and_work_is_bounded() {
        assert_eq!(
            render("| Что | Сколько |\n|---|:---:|\n| Дела | **5201** |\n| Дубли | 0 |").text,
            "Что · Дела\nСколько · 5201\n\nЧто · Дубли\nСколько · 0"
        );
        let out = render(&"*текст* ".repeat(4200));
        assert!(out.spans.len() <= 512 && out.text.ends_with("текст "));
        assert_eq!(render(&"_".repeat(32000)).text.len(), 32000);
    }
}

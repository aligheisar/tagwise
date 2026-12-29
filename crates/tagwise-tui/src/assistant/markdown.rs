use crate::theme::Theme;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

pub(crate) fn render(text: &str, theme: &Theme) -> Vec<Line<'static>> {
    let mut output = Markdown::new(theme);
    if matches!(text.trim_start().chars().next(), Some('{' | '['))
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(text)
        && (value.is_array() || value.is_object())
    {
        output.code("json", text);
        return output.lines;
    }

    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    let mut block = None::<(String, String)>;
    for event in Parser::new_ext(text, options) {
        if let Some((language, code)) = &mut block {
            if matches!(event, Event::End(TagEnd::CodeBlock)) {
                output.code(language, code);
                block = None;
            } else if let Event::Text(text) = event {
                code.push_str(&text);
            }
            continue;
        }
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                let language = match kind {
                    CodeBlockKind::Indented => String::new(),
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or("").to_owned()
                    }
                };
                block = Some((language, String::new()));
            }
            Event::Start(tag) => output.start(tag),
            Event::End(tag) => output.end(tag),
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                output.push(&text, Style::default())
            }
            Event::Code(code) => output.push(&code, theme.accent.add_modifier(Modifier::DIM)),
            Event::SoftBreak => output.push(" ", Style::default()),
            Event::HardBreak => output.flush(),
            Event::Rule => {
                output.separate();
                output.push("────────", theme.muted);
                output.separate();
            }
            Event::TaskListMarker(checked) => {
                output.push(if checked { "[x] " } else { "[ ] " }, theme.accent)
            }
            _ => {}
        }
    }
    if let Some((language, code)) = block {
        output.code(&language, &code);
    }
    output.flush();
    if output
        .lines
        .last()
        .is_some_and(|line| line.spans.is_empty())
    {
        output.lines.pop();
    }
    output.lines
}

struct Markdown<'a> {
    theme: &'a Theme,
    lines: Vec<Line<'static>>,
    current: Vec<Span<'static>>,
    styles: Vec<Style>,
    lists: Vec<Option<u64>>,
    quotes: usize,
    links: Vec<String>,
    in_cell: bool,
    cell_count: usize,
}

impl<'a> Markdown<'a> {
    fn new(theme: &'a Theme) -> Self {
        Self {
            theme,
            lines: Vec::new(),
            current: Vec::new(),
            styles: vec![Style::default()],
            lists: Vec::new(),
            quotes: 0,
            links: Vec::new(),
            in_cell: false,
            cell_count: 0,
        }
    }

    fn style(&mut self, style: Style) {
        self.styles
            .push(self.styles.last().copied().unwrap_or_default().patch(style));
    }

    fn push(&mut self, text: &str, style: Style) {
        let style = self.styles.last().copied().unwrap_or_default().patch(style);
        for (index, line) in text.split('\n').enumerate() {
            if index != 0 {
                self.flush();
            }
            if self.current.is_empty() && self.quotes > 0 {
                self.current
                    .push(Span::styled("│ ".repeat(self.quotes), self.theme.muted));
            }
            if !line.is_empty() {
                self.current.push(Span::styled(clean(line), style));
            }
        }
    }

    fn flush(&mut self) {
        if !self.current.is_empty() {
            self.lines
                .push(Line::from(std::mem::take(&mut self.current)));
        }
    }

    fn separate(&mut self) {
        self.flush();
        if self.lines.last().is_some_and(|line| !line.spans.is_empty()) {
            self.lines.push(Line::default());
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Heading { .. } => {
                self.separate();
                self.style(self.theme.heading.add_modifier(Modifier::BOLD));
            }
            Tag::Strong => self.style(Style::new().add_modifier(Modifier::BOLD)),
            Tag::Emphasis => self.style(Style::new().add_modifier(Modifier::ITALIC)),
            Tag::Strikethrough => self.style(Style::new().add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } => {
                self.links.push(dest_url.into_string());
                self.style(self.theme.accent.add_modifier(Modifier::UNDERLINED));
            }
            Tag::Image { .. } => self.push("[Image: ", self.theme.muted),
            Tag::BlockQuote(_) => {
                self.separate();
                self.quotes += 1;
            }
            Tag::List(start) => {
                self.flush();
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let indent = "  ".repeat(self.lists.len().saturating_sub(1));
                let marker = if let Some(Some(number)) = self.lists.last_mut() {
                    let marker = format!("{number}. ");
                    *number = number.saturating_add(1);
                    marker
                } else {
                    "• ".into()
                };
                self.push(&format!("{indent}{marker}"), self.theme.accent);
            }
            Tag::Table(_) => self.separate(),
            Tag::TableHead => {
                self.cell_count = 0;
                self.style(self.theme.heading.add_modifier(Modifier::BOLD));
            }
            Tag::TableRow => self.cell_count = 0,
            Tag::TableCell => {
                if self.cell_count > 0 {
                    self.push(" │ ", self.theme.muted);
                }
                self.cell_count += 1;
                self.in_cell = true;
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Heading(_) => {
                self.styles.pop();
                self.separate();
            }
            TagEnd::Link => {
                self.styles.pop();
                if let Some(url) = self.links.pop().filter(|url| !url.is_empty()) {
                    self.push(&format!(" ({url})"), self.theme.muted);
                }
            }
            TagEnd::Image => self.push("]", self.theme.muted),
            TagEnd::BlockQuote(_) => {
                self.quotes = self.quotes.saturating_sub(1);
                self.separate();
            }
            TagEnd::List(_) => {
                self.lists.pop();
                if self.lists.is_empty() {
                    self.separate();
                }
            }
            TagEnd::Item | TagEnd::TableRow => self.flush(),
            TagEnd::TableHead => {
                self.styles.pop();
                self.flush();
            }
            TagEnd::TableCell => self.in_cell = false,
            TagEnd::Table => self.separate(),
            TagEnd::Paragraph if !self.in_cell && self.lists.is_empty() => self.separate(),
            TagEnd::Paragraph if !self.in_cell => self.flush(),
            _ => {}
        }
    }

    fn code(&mut self, language: &str, source: &str) {
        self.separate();
        let is_json = language.eq_ignore_ascii_case("json");
        let formatted = if is_json {
            serde_json::from_str::<serde_json::Value>(source)
                .ok()
                .and_then(|value| serde_json::to_string_pretty(&value).ok())
        } else {
            None
        };
        let label = if language.is_empty() {
            "Code"
        } else {
            language
        };
        self.lines
            .push(Line::styled(clean(label), self.theme.heading));
        for line in formatted.as_deref().unwrap_or(source).lines() {
            let mut spans = vec![Span::styled("│ ", self.theme.muted)];
            if is_json && let Some((key, value)) = line.split_once("\": ") {
                spans.push(Span::styled(clean(&format!("{key}\"")), self.theme.accent));
                spans.push(Span::styled(": ", self.theme.muted));
                spans.push(Span::styled(clean(value), self.theme.file));
            } else {
                spans.push(Span::styled(clean(line), self.theme.file));
            }
            self.lines.push(Line::from(spans));
        }
        self.separate();
    }
}

fn clean(text: &str) -> String {
    let mut output = String::new();
    for ch in text.chars() {
        match ch {
            '\t' => output.push_str("    "),
            ch if ch.is_control() => output.extend(ch.escape_default()),
            ch => output.push(ch),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_markdown_styles_and_pretty_json() {
        let theme = Theme::default();
        let rendered = render(
            "**bold** and *italic* and ~~old~~\n\n- Item\n\n```json\n{\"id\":1}\n```",
            &theme,
        );
        let spans: Vec<_> = rendered.iter().flat_map(|line| &line.spans).collect();
        for (text, modifier) in [
            ("bold", Modifier::BOLD),
            ("italic", Modifier::ITALIC),
            ("old", Modifier::CROSSED_OUT),
        ] {
            assert!(
                spans
                    .iter()
                    .any(|span| span.content == text && span.style.add_modifier.contains(modifier))
            );
        }
        assert!(spans.iter().any(|span| span.content == "• "));
        assert!(
            rendered
                .iter()
                .any(|line| line.to_string() == "│   \"id\": 1")
        );
        assert!(
            render("{\"id\":1}", &theme)
                .iter()
                .any(|line| line.to_string() == "│   \"id\": 1")
        );
    }
}

//! Turn Markdown events into pieces.
use super::*;
use crate::{
    language::{Highlighter, Language},
    links,
    theme::*,
};
use eframe::egui::Align;
use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, Options, Parser, Tag, TagEnd,
    TextMergeWithOffset,
};
use std::hash::{DefaultHasher, Hash, Hasher};

pub const PARAGRAPH: f32 = 12.;
// Coloring is the slow part of a long document.
const COLORED: usize = 256 * 1024;

pub const PLAIN: Style = Style {
    ink: FG,
    bold: false,
    italic: false,
    strike: false,
    code: false,
    link: None,
};

pub struct Builder<'a> {
    pages: Pages,
    side: usize,
    pictures: Pictures<'a>,
    // The first byte of each line.
    starts: Vec<usize>,
    range: Range<usize>,
    from: Option<usize>,
    pub text: String,
    spans: Vec<(usize, Style)>,
    // An HTML tag names its style. Unclosed ones end with the block.
    styles: Vec<(String, Style)>,
    pub kind: Kind,
    inset: Vec<Edge>,
    marker: Option<Marker>,
    // Space inside a list without blank lines between its items.
    tight: bool,
    // The first item keeps the space above the list.
    fresh: bool,
    lists: Vec<Option<u64>>,
    pub centered: Vec<String>,
    pub anchors: Vec<String>,
    pub closed: HashSet<&'a str>,
    first: bool,
}

/// `breaks` keeps the line breaks inside a paragraph.
pub fn parse<'a>(
    text: &'a str,
    side: usize,
    breaks: bool,
    pictures: Pictures<'a>,
    cancel: &dyn Fn() -> bool,
) -> Pages {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS
        | Options::ENABLE_GFM;
    let mut b = Builder {
        pages: Pages::default(),
        side,
        pictures,
        starts: std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect(),
        range: 0..0,
        from: None,
        text: String::new(),
        spans: vec![],
        styles: vec![(String::new(), PLAIN)],
        kind: Kind::Text,
        inset: vec![],
        marker: None,
        tight: false,
        fresh: false,
        lists: vec![],
        centered: vec![],
        anchors: vec![],
        closed: html::closed(text),
        first: false,
    };
    let mut colored = 0;
    let mut align = vec![];
    // Collected until the end of the block, since tags can span lines.
    let mut html: Option<String> = None;
    let mut code: Option<(String, Language, usize)> = None;
    let mut image: Option<(String, String)> = None;
    // Text comes in parts where a character could have had a meaning.
    let events = TextMergeWithOffset::new(Parser::new_ext(text, options).into_offset_iter());
    for (event, range) in events {
        if cancel() {
            break;
        }
        b.range = range;
        match event {
            Event::Text(t) => {
                if let Some((_, alt)) = &mut image {
                    alt.push_str(&t);
                } else if let Some((code, ..)) = &mut code {
                    code.push_str(&t);
                } else {
                    b.prose(&t);
                }
            }
            Event::Code(t) => match &mut image {
                Some((_, alt)) => alt.push_str(&t),
                None => b.styled(|s| s.code = true, &t),
            },
            Event::Html(t) => match &mut html {
                Some(html) => html.push_str(&t),
                None => b.html(&t),
            },
            Event::InlineHtml(t) => b.html(&t),
            Event::InlineMath(t) | Event::DisplayMath(t) => b.push(&t),
            Event::SoftBreak => match &mut image {
                Some((_, alt)) => alt.push(' '),
                None => b.push(if breaks { "\n" } else { " " }),
            },
            Event::HardBreak => b.push("\n"),
            Event::Rule => {
                b.flush();
                b.kind = Kind::Rule;
                b.end();
            }
            Event::TaskListMarker(done) => b.marker = Some(Marker::Task(done)),
            Event::FootnoteReference(name) => {
                let link = b.link(format!("#fn-{name}"));
                b.styled(
                    |s| (s.link, s.ink) = (Some(link), ACCENT),
                    &format!("[{name}]"),
                );
            }
            Event::Start(tag) => match tag {
                Tag::Paragraph => b.flush(),
                Tag::Heading { level, .. } => {
                    b.flush();
                    b.kind = Kind::Heading(level as u8);
                    b.restyle(|s| s.bold = true);
                }
                Tag::BlockQuote(kind) => {
                    b.end_item();
                    let alert = kind.map(|kind| match kind {
                        BlockQuoteKind::Note => Alert::Note,
                        BlockQuoteKind::Tip => Alert::Tip,
                        BlockQuoteKind::Important => Alert::Important,
                        BlockQuoteKind::Warning => Alert::Warning,
                        BlockQuoteKind::Caution => Alert::Caution,
                    });
                    b.inset.push(Edge::Quote(alert));
                    if let Some(alert) = alert {
                        b.styled(|s| (s.bold, s.ink) = (true, alert.ink()), alert.name());
                        b.end();
                    } else {
                        b.restyle(|s| s.ink = DIM);
                    }
                }
                Tag::CodeBlock(kind) => {
                    b.flush();
                    let (language, fence) = match kind {
                        CodeBlockKind::Fenced(tag) => (Language::fence(&tag), 1),
                        CodeBlockKind::Indented => (None, 0),
                    };
                    code = Some((String::new(), language.unwrap_or_default(), fence));
                }
                Tag::MetadataBlock(_) => code = Some((String::new(), Language("YAML"), 1)),
                Tag::HtmlBlock => {
                    b.flush();
                    html = Some(String::new());
                }
                Tag::List(start) => {
                    b.end_item();
                    b.fresh = b.lists.is_empty();
                    b.lists.push(start);
                }
                Tag::Item => {
                    b.end_item();
                    let label = match b.lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{}.", *n - 1)
                        }
                        _ => "•".into(),
                    };
                    b.inset.push(Edge::List);
                    b.marker = Some(Marker::Label(label));
                    b.from = Some(b.range.start);
                }
                Tag::FootnoteDefinition(name) => {
                    b.flush();
                    b.anchors.push(format!("fn-{name}"));
                    b.inset.push(Edge::List);
                    b.marker = Some(Marker::Label(format!("{name}.")));
                }
                Tag::Table(columns) => {
                    b.flush();
                    align = columns
                        .iter()
                        .map(|a| match a {
                            Alignment::Right => Align::RIGHT,
                            Alignment::Center => Align::Center,
                            _ => Align::LEFT,
                        })
                        .collect();
                    b.first = true;
                }
                Tag::TableHead | Tag::TableRow => {
                    let header = matches!(tag, Tag::TableHead);
                    b.kind = Kind::Row {
                        header,
                        cells: vec![],
                    };
                    if header {
                        b.restyle(|s| s.bold = true);
                    }
                }
                Tag::TableCell => {
                    if matches!(&b.kind, Kind::Row { cells, .. } if !cells.is_empty()) {
                        b.end_cell();
                        b.push("\t");
                    }
                    let at = b.text.len();
                    if let Kind::Row { cells, .. } = &mut b.kind {
                        let align = align.get(cells.len()).copied().unwrap_or(Align::LEFT);
                        cells.push((at..at, align));
                    }
                }
                Tag::Emphasis => b.restyle(|s| s.italic = true),
                Tag::Strong => b.restyle(|s| s.bold = true),
                Tag::Strikethrough => b.restyle(|s| s.strike = true),
                Tag::Link { dest_url, .. } => {
                    let link = b.link(dest_url.into());
                    b.restyle(|s| (s.link, s.ink) = (Some(link), ACCENT));
                }
                Tag::Image { dest_url, .. } => image = Some((dest_url.into(), String::new())),
                Tag::Superscript
                | Tag::Subscript
                | Tag::DefinitionList
                | Tag::DefinitionListTitle
                | Tag::DefinitionListDefinition => (),
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => b.flush(),
                TagEnd::Heading(_) => {
                    b.unstyle();
                    b.end();
                }
                TagEnd::BlockQuote(alert) => {
                    b.flush();
                    b.inset.pop();
                    if alert.is_none() {
                        b.unstyle();
                    }
                }
                TagEnd::CodeBlock | TagEnd::MetadataBlock(_) => {
                    if let Some((code, mut language, fence)) = code.take() {
                        colored += code.len();
                        if colored > COLORED {
                            language = Language::PLAIN;
                        }
                        b.code(&code, language, fence);
                    }
                }
                TagEnd::HtmlBlock => {
                    if let Some(html) = html.take() {
                        b.html(&html);
                        b.flush();
                        b.close_tags();
                    }
                }
                TagEnd::List(_) => {
                    b.lists.pop();
                }
                TagEnd::Item | TagEnd::FootnoteDefinition => {
                    b.end_item();
                    b.inset.pop();
                }
                TagEnd::TableHead | TagEnd::TableRow => {
                    b.end_cell();
                    if matches!(tag, TagEnd::TableHead) {
                        b.unstyle();
                    }
                    b.end();
                }
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link => {
                    b.unstyle();
                }
                TagEnd::Image => {
                    if let Some((url, alt)) = image.take() {
                        b.image(&url, &alt, None);
                    }
                }
                TagEnd::Table
                | TagEnd::TableCell
                | TagEnd::Superscript
                | TagEnd::Subscript
                | TagEnd::DefinitionList
                | TagEnd::DefinitionListTitle
                | TagEnd::DefinitionListDefinition => (),
            },
        }
    }
    b.flush();
    b.pages
}

impl Alert {
    pub fn name(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Tip => "Tip",
            Self::Important => "Important",
            Self::Warning => "Warning",
            Self::Caution => "Caution",
        }
    }
    pub fn ink(self) -> Color32 {
        match self {
            Self::Note => MEMBER,
            Self::Tip => PLUS,
            Self::Important => MODIFIER,
            Self::Warning => TYPE,
            Self::Caution => MINUS,
        }
    }
}

impl Builder<'_> {
    pub fn style(&self) -> Style {
        self.styles.last().unwrap().1
    }

    fn restyle(&mut self, change: impl FnOnce(&mut Style)) {
        self.open("", change);
    }

    fn unstyle(&mut self) {
        self.close_tags();
        self.styles.pop();
    }

    pub fn open(&mut self, tag: &str, change: impl FnOnce(&mut Style)) {
        let mut style = self.style();
        change(&mut style);
        self.styles.push((tag.into(), style));
    }

    // Leave Markdown around the tag alone.
    pub fn close(&mut self, tag: &str) {
        let own = self.styles.iter().rposition(|(t, _)| t.is_empty());
        if let Some(i) = self.styles.iter().rposition(|(t, _)| t == tag)
            && own < Some(i)
        {
            self.styles.truncate(i);
        }
    }

    fn close_tags(&mut self) {
        while self.styles.pop_if(|(tag, _)| !tag.is_empty()).is_some() {}
    }

    /// Where an HTML block begins or ends. In a table that is only a new line.
    pub fn block(&mut self) {
        // A paragraph in a list item stays next to its bullet.
        if self.text.trim_end().ends_with('•') {
            return;
        }
        let Kind::Row { cells, .. } = &self.kind else {
            return self.flush();
        };
        let start = cells.last().map_or(0, |(cell, _)| cell.start);
        self.trim(start);
        if self.text.len() > start {
            self.push("\n");
        }
    }

    fn trim(&mut self, start: usize) {
        let end = start + self.text[start..].trim_end().len();
        self.text.truncate(end);
        for (to, _) in &mut self.spans {
            *to = (*to).min(end);
        }
        self.spans.dedup_by_key(|(to, _)| *to);
    }

    fn end_cell(&mut self) {
        if let Kind::Row { cells, .. } = &self.kind
            && let Some((cell, _)) = cells.last()
        {
            self.trim(cell.start);
        }
        if let Kind::Row { cells, .. } = &mut self.kind
            && let Some((cell, _)) = cells.last_mut()
        {
            cell.end = self.text.len();
        }
    }

    fn styled(&mut self, change: impl FnOnce(&mut Style), text: &str) {
        self.restyle(change);
        self.push(text);
        self.unstyle();
    }

    pub fn link(&mut self, url: String) -> u32 {
        self.pages.links.push(url);
        self.pages.links.len() as u32 - 1
    }

    // An address on its own is a link as well.
    fn prose(&mut self, text: &str) {
        let mut end = 0;
        if self.style().link.is_none() {
            for span in links::addresses(text) {
                self.push(&text[end..span.start]);
                let link = self.link(text[span.clone()].into());
                self.styled(
                    |s| (s.link, s.ink) = (Some(link), ACCENT),
                    &text[span.clone()],
                );
                end = span.end;
            }
        }
        self.push(&text[end..]);
    }

    pub fn push(&mut self, mut text: &str) {
        if self.text.is_empty() && matches!(self.kind, Kind::Text | Kind::Heading(_)) {
            text = text.trim_start();
        } else if self.text.ends_with('\n') {
            text = text.trim_start_matches(' ');
        }
        if text.is_empty() {
            return;
        }
        self.from.get_or_insert(self.range.start);
        self.text.push_str(text);
        let (end, style) = (self.text.len(), self.style());
        match self.spans.last_mut() {
            Some(last) if last.1 == style => last.0 = end,
            _ => self.spans.push((end, style)),
        }
    }

    fn line(&self, byte: usize) -> usize {
        self.starts
            .partition_point(|&s| s <= byte)
            .saturating_sub(1)
    }

    // A picture gets a row of its own. Without one, its description links to
    // it. Nothing is downloaded, which would tell the server who is reading.
    pub fn image(&mut self, url: &str, alt: &str, width: Option<f32>) {
        let picture = match self.kind {
            Kind::Row { .. } => None,
            _ => (self.pictures)(self.side, url),
        };
        let Some((picture, content)) = picture else {
            let name = url.rsplit('/').next().unwrap_or(url);
            let link = self.style().link.unwrap_or_else(|| self.link(url.into()));
            let text = if alt.is_empty() { name } else { alt };
            self.styled(|s| (s.link, s.ink) = (Some(link), ACCENT), text);
            return;
        };
        let kind = std::mem::replace(&mut self.kind, Kind::Text);
        self.flush();
        let link = self.style().link;
        self.kind = Kind::Image {
            picture,
            width,
            link,
        };
        self.piece(content);
        self.kind = kind;
    }

    pub fn flush(&mut self) {
        if self.text.trim().is_empty() {
            self.text.clear();
            self.spans.clear();
        } else {
            self.end();
        }
    }

    // An item can hold nothing but another list or a quote.
    fn end_item(&mut self) {
        if self.marker.is_some() || !self.text.trim().is_empty() {
            self.tight = true;
            self.end();
            self.tight = false;
        }
    }

    pub fn end(&mut self) {
        self.piece(0);
    }

    fn code(&mut self, code: &str, language: Language, fence: usize) {
        let mut lexer = (language != Language::PLAIN).then(|| Highlighter::new(language));
        let start = self.line(self.range.start) + fence;
        self.first = true;
        for (i, line) in code.split_inclusive('\n').enumerate() {
            let mut color = |part: &str, ink| {
                let part = part.trim_end_matches(['\r', '\n']);
                if !part.is_empty() {
                    self.text.push_str(part);
                    self.spans.push((self.text.len(), Style { ink, ..PLAIN }));
                }
            };
            match &mut lexer {
                Some(lexer) => lexer.line(line, color),
                None => color(line, CODE),
            }
            self.kind = Kind::Code;
            self.from = self.starts.get(start + i).copied();
            self.range.end = self.from.unwrap_or(0);
            self.end();
        }
        self.first = false;
    }

    fn piece(&mut self, content: u64) {
        if matches!(self.kind, Kind::Text | Kind::Heading(_)) {
            self.trim(0);
        }
        let text = std::mem::take(&mut self.text);
        let spans = std::mem::take(&mut self.spans);
        let kind = std::mem::replace(&mut self.kind, Kind::Text);
        let marker = self.marker.take();
        let from = self.from.take().unwrap_or(self.range.start);
        let lines = self.line(from)..self.line(self.range.end.max(from + 1) - 1) + 1;

        let mut key = DefaultHasher::new();
        std::mem::discriminant(&kind).hash(&mut key);
        (&text, &self.inset, content, self.centered.is_empty()).hash(&mut key);
        if let Some(Marker::Task(done)) = &marker {
            done.hash(&mut key);
        }
        (marker.is_some(), matches!(kind, Kind::Code)).hash(&mut key);
        match &kind {
            Kind::Heading(level) => level.hash(&mut key),
            Kind::Row { header, .. } => header.hash(&mut key),
            Kind::Image { width, .. } => width.map(f32::to_bits).hash(&mut key),
            _ => (),
        }
        if !matches!(kind, Kind::Code) {
            for (end, s) in &spans {
                let link = s.link.map(|i| &self.pages.links[i as usize]);
                (end, s.bold, s.italic, s.strike, s.code, link).hash(&mut key);
            }
        }

        let index = self.pages.pieces.len();
        for name in self.anchors.drain(..) {
            self.pages.anchors.entry(name).or_insert(index);
        }
        if let Kind::Heading(_) = kind {
            let slug = slug(&text);
            let mut name = slug.clone();
            for n in 1.. {
                if !self.pages.anchors.contains_key(&name) {
                    break;
                }
                name = format!("{slug}-{n}");
            }
            self.pages.anchors.insert(name, index);
        }
        let gap = match kind {
            Kind::Code | Kind::Row { .. } if !self.first => 0.,
            Kind::Heading(..=2) => 28.,
            Kind::Heading(_) => 22.,
            Kind::Rule => 20.,
            _ if self.tight && !self.fresh => 5.,
            _ => PARAGRAPH,
        };
        self.fresh = false;
        let first = self.first && matches!(kind, Kind::Code | Kind::Row { .. });
        self.first &= !first;
        self.pages.pieces.push(Piece {
            kind,
            text,
            spans,
            inset: self.inset.clone(),
            marker,
            centered: !self.centered.is_empty(),
            first,
            gap: if index == 0 { 0. } else { gap },
            lines,
            key: key.finish(),
            side: None,
            words: vec![],
            group: 0,
        });
    }
}

// The name GitHub gives a heading.
fn slug(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

//! Reads the Markdown in a reply into plain pieces that each system's panel draws itself.
//!
//! The text can be shaped by whatever was on the screen, so nothing in it is trusted: HTML stays
//! visible as text, pictures are never loaded, and only web and mail links can be clicked.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Text,
    Heading(u8),
    /// The marker is a bullet or a number, and only there on the first paragraph of the item.
    Item { depth: usize, marker: Option<String> },
    Code,
    Rule,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub kind: Kind,
    pub spans: Vec<Span>,
}

const DEEPEST: usize = 6;

/// The address to open for this link, if it is one that may be opened.
pub fn safe_link(url: &str) -> Option<String> {
    let url = url.trim();
    let lower = url.to_lowercase();
    let known = ["https://", "http://", "mailto:"].iter().any(|s| lower.starts_with(s) && url.len() > s.len());
    (known && !url.chars().any(|c| c.is_control() || c.is_whitespace())).then(|| url.into())
}

fn host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let place = rest.split(['/', '?', '#', '\\']).next()?;
    let name = place.rsplit('@').next()?.split(':').next()?.to_lowercase();
    Some(name.strip_prefix("www.").unwrap_or(&name).to_string())
}

/// Where a link really goes, if its text names another address.
fn unmasked(text: &str, url: &str) -> Option<String> {
    let text = text.trim();
    let goes = host(url).unwrap_or_else(|| url.into());
    let claimed = if text.contains("://") { host(text) } else { host(&format!("https://{text}")) }?;
    let address = !text.contains(char::is_whitespace) && claimed.contains('.') && !claimed.ends_with('.');
    (address && claimed != goes && !(url.to_lowercase().starts_with("mailto:") && url[7..].eq_ignore_ascii_case(text))).then_some(goes)
}

#[derive(Default)]
struct Reader {
    blocks: Vec<Block>,
    spans: Vec<Span>,
    bold: usize,
    italic: usize,
    link: Option<String>,
    link_text: String,
    heading: Option<u8>,
    code: bool,
    /// The next number of each open list. None has bullets.
    lists: Vec<Option<u64>>,
    marker: Option<String>,
}

impl Reader {
    fn add(&mut self, text: &str, code: bool) {
        if text.is_empty() {
            return;
        }
        if self.link.is_some() {
            self.link_text += text;
        }
        let span = Span { text: text.into(), bold: self.bold > 0, italic: self.italic > 0, code, link: self.link.clone() };
        match self.spans.last_mut() {
            Some(s) if (s.bold, s.italic, s.code, &s.link) == (span.bold, span.italic, span.code, &span.link) => s.text += text,
            _ => self.spans.push(span),
        }
    }

    fn end_block(&mut self) {
        let mut spans = std::mem::take(&mut self.spans);
        if self.code {
            if let Some(s) = spans.last_mut() {
                s.text.truncate(s.text.trim_end_matches('\n').len());
            }
        }
        if spans.is_empty() && self.marker.is_none() {
            return;
        }
        let kind = if self.code {
            Kind::Code
        } else if let Some(level) = self.heading {
            Kind::Heading(level)
        } else if !self.lists.is_empty() {
            Kind::Item { depth: self.lists.len().min(DEEPEST) - 1, marker: self.marker.take() }
        } else {
            Kind::Text
        };
        self.blocks.push(Block { kind, spans });
    }
}

pub fn parse(text: &str) -> Vec<Block> {
    let mut r = Reader::default();
    for event in Parser::new_ext(text, Options::empty()) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    r.end_block();
                    r.heading = Some(level as u8);
                }
                Tag::CodeBlock(_) => {
                    r.end_block();
                    r.code = true;
                }
                Tag::List(first) => {
                    r.end_block();
                    r.lists.push(first);
                }
                Tag::Item => {
                    r.end_block();
                    r.marker = Some(match r.lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{}.", *n - 1)
                        }
                        _ => "•".into(),
                    });
                }
                Tag::Strong => r.bold += 1,
                Tag::Emphasis => r.italic += 1,
                Tag::Link { dest_url, .. } => {
                    r.link = safe_link(&dest_url);
                    r.link_text.clear();
                }
                Tag::Image { .. } => r.add("[picture] ", false),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph | TagEnd::Item | TagEnd::HtmlBlock => r.end_block(),
                TagEnd::Heading(_) => {
                    r.end_block();
                    r.heading = None;
                }
                TagEnd::CodeBlock => {
                    r.end_block();
                    r.code = false;
                }
                TagEnd::List(_) => {
                    r.end_block();
                    r.lists.pop();
                }
                TagEnd::Strong => r.bold = r.bold.saturating_sub(1),
                TagEnd::Emphasis => r.italic = r.italic.saturating_sub(1),
                TagEnd::Link => {
                    if let Some(url) = r.link.take() {
                        if let Some(real) = unmasked(&r.link_text, &url) {
                            r.add(&format!(" ({real})"), false);
                        }
                    }
                }
                _ => {}
            },
            Event::Text(t) => r.add(&t, r.code),
            Event::Code(t) => r.add(&t, true),
            Event::Html(t) | Event::InlineHtml(t) => r.add(&t, false),
            // A reply's own line breaks are meant.
            Event::SoftBreak | Event::HardBreak => r.add("\n", false),
            Event::Rule => {
                r.end_block();
                r.blocks.push(Block { kind: Kind::Rule, spans: vec![] });
            }
            _ => {}
        }
    }
    r.end_block();
    r.blocks
}

/// Lays out the pieces of a reply where the system has no text view that does it. Windows uses it.
#[cfg(any(windows, test))]
pub mod flow {
    use super::{Block, Kind, Span};

    /// Which font a piece needs.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct Face {
        /// 0 is ordinary text; 1 to 3 are headings.
        pub heading: u8,
        pub bold: bool,
        pub italic: bool,
        pub code: bool,
    }

    #[derive(Clone, Debug, PartialEq)]
    pub struct Run {
        pub x: i32,
        pub y: i32,
        pub w: i32,
        pub h: i32,
        pub text: String,
        pub face: Face,
        pub link: Option<String>,
    }

    /// The box behind a code block, or a rule if it has no height.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Panel {
        pub x: i32,
        pub y: i32,
        pub w: i32,
        pub h: i32,
    }

    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Page {
        pub runs: Vec<Run>,
        pub panels: Vec<Panel>,
        pub height: i32,
    }

    fn face(kind: &Kind, span: &Span) -> Face {
        let heading = if let Kind::Heading(n) = kind { (*n).clamp(1, 3) } else { 0 };
        Face { heading, bold: span.bold || heading > 0, italic: span.italic, code: span.code || *kind == Kind::Code }
    }

    /// Words with the spaces after them, and line breaks on their own.
    fn words(text: &str) -> Vec<&str> {
        let mut out = vec![];
        let mut start = 0;
        let mut space = false;
        for (i, c) in text.char_indices() {
            if c == '\n' {
                if i > start {
                    out.push(&text[start..i]);
                }
                out.push("\n");
                start = i + 1;
                space = false;
                continue;
            }
            if space && c != ' ' && i > start {
                out.push(&text[start..i]);
                start = i;
            }
            space = c == ' ';
        }
        if start < text.len() {
            out.push(&text[start..]);
        }
        out
    }

    /// `size` measures a text on one line. `unit` is the width of one point.
    pub fn lay_out(blocks: &[Block], width: i32, unit: f64, mut size: impl FnMut(&str, Face) -> (i32, i32)) -> Page {
        let px = |v: f64| (v * unit).round() as i32;
        let mut page = Page::default();
        let mut y = 0;
        for (n, block) in blocks.iter().enumerate() {
            if n > 0 {
                let list = |b: &Block| matches!(b.kind, Kind::Item { .. });
                y += px(if list(block) && list(&blocks[n - 1]) { 3.0 } else { 8.0 });
            }
            if block.kind == Kind::Rule {
                page.panels.push(Panel { x: 0, y: y + px(3.0), w: width, h: 0 });
                y += px(7.0);
                continue;
            }
            let code = block.kind == Kind::Code;
            let inset = if code { px(8.0) } else { 0 };
            let mut left = inset;
            let top = y;
            y += if code { px(6.0) } else { 0 };
            if let Kind::Item { depth, marker } = &block.kind {
                left = px(18.0) * (*depth as i32 + 1);
                if let Some(m) = marker {
                    let f = Face::default();
                    let (w, h) = size(m, f);
                    left = left.max(px(18.0) * *depth as i32 + w + px(5.0));
                    page.runs.push(Run { x: px(18.0) * *depth as i32, y, w, h, text: m.clone(), face: f, link: None });
                }
            }
            let right = (width - inset).max(left + 1);
            let usual = size("Ag", Face { code, ..face(&block.kind, &Span::default()) }).1;
            let (mut x, mut line, mut first) = (left, usual, page.runs.len());
            // Sits every piece of a finished line on the same bottom edge.
            let finish = |page: &mut Page, first: &mut usize, x: &mut i32, y: &mut i32, line: &mut i32| {
                for r in &mut page.runs[*first..] {
                    r.y = *y + *line - r.h;
                }
                *first = page.runs.len();
                *y += *line;
                *x = left;
                *line = usual;
            };
            for span in &block.spans {
                let f = face(&block.kind, span);
                for word in words(&span.text) {
                    if word == "\n" {
                        finish(&mut page, &mut first, &mut x, &mut y, &mut line);
                        continue;
                    }
                    let mut rest = word;
                    while !rest.is_empty() {
                        // Spaces may hang over the edge.
                        let solid = rest.trim_end_matches(' ');
                        let mut part = rest;
                        if x + size(solid, f).0 > right {
                            if x > left {
                                finish(&mut page, &mut first, &mut x, &mut y, &mut line);
                                continue;
                            }
                            // Too long for any line, such as an address: break it where it has to.
                            let ends: Vec<usize> = rest.char_indices().map(|(i, c)| i + c.len_utf8()).collect();
                            let fits = ends.partition_point(|&e| size(&rest[..e], f).0 <= right - left).max(1);
                            part = &rest[..ends[fits - 1]];
                        }
                        let (w, h) = size(part, f);
                        line = line.max(h);
                        match page.runs[first..].last_mut() {
                            Some(r) if r.face == f && r.link == span.link => {
                                r.text += part;
                                r.w += w;
                            }
                            _ => page.runs.push(Run { x, y, w, h, text: part.into(), face: f, link: span.link.clone() }),
                        }
                        x += w;
                        rest = &rest[part.len()..];
                    }
                }
            }
            finish(&mut page, &mut first, &mut x, &mut y, &mut line);
            if code {
                y += px(6.0);
                page.panels.push(Panel { x: 0, y: top, w: width, h: y - top });
            }
        }
        page.height = y;
        page
    }
}

#[cfg(test)]
mod tests {
    use super::flow::{lay_out, Face};
    use super::*;

    fn plain(b: &Block) -> String {
        b.spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn the_usual_marks_are_read() {
        let b = parse("# Title\nSome **bold**, *italic* and `code`.\n\n- one\n  - deeper\n- two\n\n3. three\n4. four\n\n```rust\nlet a = 1;\n  b\n```\n\n---\nEnd");
        let kinds: Vec<_> = b.iter().map(|b| b.kind.clone()).collect();
        let item = |depth, m: &str| Kind::Item { depth, marker: Some(m.into()) };
        assert_eq!(kinds, [Kind::Heading(1), Kind::Text, item(0, "•"), item(1, "•"), item(0, "•"), item(0, "3."), item(0, "4."), Kind::Code, Kind::Rule, Kind::Text]);
        assert_eq!(plain(&b[7]), "let a = 1;\n  b");
        let s = &b[1].spans;
        assert!(s[1].bold && s[1].text == "bold" && s[3].italic && s[5].code && !s[6].code);
    }

    #[test]
    fn plain_replies_stay_as_they_are() {
        let b = parse("Done. 2 * 3 * 4 = 24, file_name_here and C:\\new\nNext line?");
        assert_eq!(b.len(), 1);
        assert_eq!(plain(&b[0]), "Done. 2 * 3 * 4 = 24, file_name_here and C:\\new\nNext line?");
        assert!(parse("").is_empty());
    }

    #[test]
    fn only_web_and_mail_links_can_be_clicked() {
        let link = |t: &str| parse(t)[0].spans.iter().find_map(|s| s.link.clone());
        assert_eq!(link("[a](https://example.com/x)").as_deref(), Some("https://example.com/x"));
        assert_eq!(link("<mailto:a@b.co>").as_deref(), Some("mailto:a@b.co"));
        for bad in ["[a](javascript:alert(1))", "[a](file:///etc/passwd)", "[a](shortcuts://run)", "[a](/etc)", "[a](https://)", "[a](data:text/html,x)"] {
            assert_eq!(link(bad), None, "{bad}");
            assert!(plain(&parse(bad)[0]).starts_with('a'), "{bad}");
        }
    }

    #[test]
    fn a_link_that_names_another_address_shows_where_it_goes() {
        let text = |t: &str| plain(&parse(t)[0]);
        assert_eq!(text("[https://bank.com](https://evil.example/x)"), "https://bank.com (evil.example)");
        assert_eq!(text("[bank.com](https://bank.com@evil.example)"), "bank.com (evil.example)");
        assert_eq!(text("[www.bank.com/a](https://bank.com/b)"), "www.bank.com/a");
        assert_eq!(text("[the docs](https://example.com)"), "the docs");
        assert_eq!(text("<https://example.com/a>"), "https://example.com/a");
        assert_eq!(text("[a@b.co](mailto:a@b.co)"), "a@b.co");
    }

    #[test]
    fn html_and_pictures_are_only_text() {
        let all = |t: &str| parse(t).iter().map(plain).collect::<Vec<_>>().join("|");
        assert_eq!(all("a <b onclick=x>c</b>"), "a <b onclick=x>c</b>");
        assert!(all("<script>alert(1)</script>").contains("<script>"));
        assert_eq!(all("![a cat](https://example.com/track.png)"), "[picture] a cat");
        assert!(parse("![a cat](https://example.com/track.png)")[0].spans.iter().all(|s| s.link.is_none()));
    }

    #[test]
    fn hostile_nesting_does_no_harm() {
        for t in ["> ".repeat(20_000), "- ".repeat(5_000), "*".repeat(50_000), "[".repeat(20_000), "```".into()] {
            parse(&t);
        }
        let deep = (0..40).map(|n| format!("{}- x\n", "  ".repeat(n))).collect::<String>();
        assert!(parse(&deep).iter().all(|b| !matches!(b.kind, Kind::Item { depth, .. } if depth >= DEEPEST)));
    }

    /// Every character is 10 wide; code is 12 high and the rest 20.
    fn size(t: &str, f: Face) -> (i32, i32) {
        (t.chars().count() as i32 * 10, if f.code { 12 } else { 20 })
    }

    #[test]
    fn lines_wrap_inside_the_width_and_lose_nothing() {
        let text = "Some **bold words** and `code` then [a link](https://example.com) and averyveryverylongwordthatfitsnowhere end";
        let p = lay_out(&parse(text), 200, 1.0, size);
        assert!(p.runs.iter().all(|r| r.x + r.text.trim_end().chars().count() as i32 * 10 <= 200), "{:?}", p.runs);
        let all: String = p.runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(all, "Some bold words and code then a link and averyveryverylongwordthatfitsnowhere end");
        assert!(p.runs.iter().any(|r| r.link.is_some() && r.text.contains("link")));
        // Small text sits at the bottom of its line.
        let code = p.runs.iter().find(|r| r.face.code).unwrap();
        assert!(p.runs.iter().any(|r| !r.face.code && r.y + r.h == code.y + code.h));
        assert_eq!(p.height % 20, 0);
    }

    #[test]
    fn code_gets_a_box_and_lists_an_indent() {
        let p = lay_out(&parse("- one\n\n```\na\n\nb\n```"), 200, 1.0, size);
        assert_eq!((p.runs[0].text.as_str(), p.runs[0].x, p.runs[1].x), ("•", 0, 18));
        assert_eq!(p.panels.len(), 1);
        assert_eq!(p.panels[0].h, 3 * 12 + 12);
        assert_eq!(p.panels[0].y + p.panels[0].h, p.height);
        // Too narrow for anything still ends.
        lay_out(&parse("wide 世界 text"), 1, 1.0, size);
    }
}

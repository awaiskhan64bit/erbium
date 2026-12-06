//! Reader mode: extract the main article from a page's HTML in Rust.
//!
//! This is step 2 of ENGINE_PORTING.md (parsing in Rust) applied to the shell:
//! the page's HTML is parsed with html5ever (through scraper), scored, and
//! reduced to text blocks. The page's scripts are never executed here; the
//! result is plain text that the UI layer injects with textContent.

use std::cmp::Ordering;

use scraper::{ElementRef, Html, Selector};

/// RAM policy: refuse documents larger than this. The page-side collector
/// enforces the same cap before sending, and the shell checks it again.
pub const READER_HTML_CAP: usize = 4 * 1024 * 1024;

/// RAM policy: what the reader keeps from one page.
const MAX_BLOCKS: usize = 200;
const MAX_CHARS: usize = 100_000;
const MIN_ARTICLE_CHARS: usize = 200;
const MIN_PARAGRAPH_CHARS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading(String),
    Paragraph(String),
}

impl Block {
    pub fn text(&self) -> &str {
        match self {
            Block::Heading(text) | Block::Paragraph(text) => text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Article {
    pub title: String,
    pub blocks: Vec<Block>,
}

/// Extract the article, or None when the page has no substantial text.
pub fn extract_article(html: &str) -> Option<Article> {
    if html.is_empty() || html.len() > READER_HTML_CAP {
        return None;
    }
    let doc = Html::parse_document(html);
    let candidate = best_candidate(&doc)?;

    let h1 = Selector::parse("h1").expect("static selector");
    let title_sel = Selector::parse("title").expect("static selector");
    let title = candidate
        .select(&h1)
        .next()
        .map(|el| clean_text(&el.text().collect::<String>()))
        .filter(|text| !text.is_empty())
        .or_else(|| {
            doc.select(&title_sel)
                .next()
                .map(|el| clean_text(&el.text().collect::<String>()))
                .filter(|text| !text.is_empty())
        })
        .unwrap_or_else(|| "Reader".to_string());

    let mut blocks = Vec::new();
    let links = Selector::parse("a").expect("static selector");
    collect_blocks(candidate, &links, &mut blocks);
    if blocks.iter().map(|block| block.text().len()).sum::<usize>() < MIN_ARTICLE_CHARS {
        return None;
    }
    Some(Article { title, blocks })
}

/// Pick the element that looks most like the article body. Wrappers lose to
/// real articles because prose density and link density are both scored.
fn best_candidate(doc: &Html) -> Option<ElementRef<'_>> {
    let candidates = Selector::parse("article, main, [role=main], div, section, body")
        .expect("static selector");
    doc.select(&candidates)
        .map(|element| (score(&element), element))
        .filter(|(score, _)| *score > 0.0)
        .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal))
        .map(|(_, element)| element)
}

fn score(element: &ElementRef<'_>) -> f64 {
    let text_len = element.text().map(|text| text.trim().len()).sum::<usize>();
    if text_len < MIN_ARTICLE_CHARS {
        return 0.0;
    }
    let prose = Selector::parse("p, li, blockquote").expect("static selector");
    let links = Selector::parse("a").expect("static selector");
    let prose_len = element
        .select(&prose)
        .map(|el| el.text().collect::<String>().trim().len())
        .sum::<usize>();
    if prose_len < MIN_ARTICLE_CHARS {
        return 0.0;
    }
    let link_len = element
        .select(&links)
        .map(|el| el.text().collect::<String>().trim().len())
        .sum::<usize>();
    let link_density = (link_len as f64 / text_len as f64).min(1.0);
    let prose_density = prose_len as f64 / text_len as f64;
    let tag_bonus = match element.value().name() {
        "article" => 500.0,
        "main" => 300.0,
        _ => 0.0,
    };
    prose_len as f64 * prose_density * (1.0 - link_density) + tag_bonus
}

fn collect_blocks(element: ElementRef<'_>, links: &Selector, out: &mut Vec<Block>) {
    for child in element.child_elements() {
        match child.value().name() {
            "script" | "style" | "noscript" | "template" | "svg" | "iframe" | "form" | "nav"
            | "header" | "footer" | "aside" => continue,
            "p" | "li" | "blockquote" => {
                let text = clean_text(&child.text().collect::<String>());
                if text.len() < MIN_PARAGRAPH_CHARS || mostly_links(&child, links, &text) {
                    continue;
                }
                push_block(out, Block::Paragraph(text));
            }
            "h1" | "h2" | "h3" | "h4" => {
                let text = clean_text(&child.text().collect::<String>());
                if !text.is_empty() {
                    push_block(out, Block::Heading(text));
                }
            }
            _ => collect_blocks(child, links, out),
        }
    }
}

/// A paragraph that is mostly anchor text is navigation, not prose.
fn mostly_links(element: &ElementRef<'_>, links: &Selector, text: &str) -> bool {
    let link_len = element
        .select(links)
        .map(|el| el.text().collect::<String>().trim().len())
        .sum::<usize>();
    link_len * 2 > text.len()
}

fn push_block(out: &mut Vec<Block>, block: Block) {
    if out.len() >= MAX_BLOCKS {
        return;
    }
    let text = block.text();
    if out.iter().any(|existing| existing.text() == text) {
        return;
    }
    let chars = out.iter().map(|existing| existing.text().len()).sum::<usize>();
    if chars + text.len() > MAX_CHARS {
        return;
    }
    out.push(block);
}

fn clean_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filler() -> String {
        "This is a substantial paragraph of the actual article body. ".repeat(8)
    }

    #[test]
    fn prefers_the_article_over_navigation_and_footer() {
        let nav = format!("<nav>{}</nav>", "<a href=\"/x\">Nav link</a> ".repeat(30));
        let html = format!(
            "<html><head><title>Site | Section</title></head><body>{nav}\
             <article><h1>The Real Title</h1><p>{}</p><p>{}</p></article>\
             <footer><p>Copyright and footer junk that should not be read.</p></footer>\
             </body></html>",
            filler(),
            filler()
        );
        let article = extract_article(&html).expect("article");
        assert_eq!(article.title, "The Real Title");
        assert!(article
            .blocks
            .iter()
            .any(|block| block.text().contains("substantial paragraph")));
        assert!(!article.blocks.iter().any(|block| block.text().contains("Nav link")));
        assert!(!article
            .blocks
            .iter()
            .any(|block| block.text().contains("footer junk")));
    }

    #[test]
    fn strips_scripts_and_styles() {
        let html = format!(
            "<article><h1>Title</h1><script>evil()</script><style>.x {{ color: red }}</style>\
             <p>{}</p></article>",
            "body text ".repeat(30)
        );
        let article = extract_article(&html).expect("article");
        assert!(!article.blocks.iter().any(|block| block.text().contains("evil")));
        assert!(!article.blocks.iter().any(|block| block.text().contains("color")));
    }

    #[test]
    fn recovers_from_broken_markup() {
        let html = format!(
            "<article><h1>Broken<p>{}</p><p>{}",
            "one ".repeat(40),
            "two ".repeat(40)
        );
        let article = extract_article(&html).expect("article");
        assert!(article.blocks.iter().any(|block| block.text().contains("one one")));
        assert!(article.blocks.iter().any(|block| block.text().contains("two two")));
    }

    #[test]
    fn rejects_a_page_that_is_only_links() {
        let html = format!(
            "<html><body><nav>{}</nav></body></html>",
            "<a href=\"/\">link</a>".repeat(100)
        );
        assert!(extract_article(&html).is_none());
    }

    #[test]
    fn title_falls_back_to_the_document_title() {
        let html = format!(
            "<html><head><title>Doc Title</title></head><body><div><p>{}</p></div></body></html>",
            "text ".repeat(100)
        );
        assert_eq!(extract_article(&html).expect("article").title, "Doc Title");
    }

    #[test]
    fn output_is_bounded() {
        let mut html = String::from("<article>");
        for i in 0..1000 {
            html.push_str(&format!(
                "<p>Paragraph number {i} with enough text to survive the filter.</p>"
            ));
        }
        html.push_str("</article>");
        let article = extract_article(&html).expect("article");
        assert!(article.blocks.len() <= MAX_BLOCKS);
        assert!(article.blocks.iter().map(|block| block.text().len()).sum::<usize>() <= MAX_CHARS);
    }

    #[test]
    fn repeated_blocks_are_deduped() {
        let paragraph = "A repeated paragraph that is long enough to be kept. ".repeat(6);
        let html = format!("<article><p>{paragraph}</p><p>{paragraph}</p></article>");
        let article = extract_article(&html).expect("article");
        assert_eq!(
            article
                .blocks
                .iter()
                .filter(|block| matches!(block, Block::Paragraph(_)))
                .count(),
            1
        );
    }

    #[test]
    fn rejects_oversized_documents() {
        let html = "a".repeat(READER_HTML_CAP + 1);
        assert!(extract_article(&html).is_none());
    }

    #[test]
    fn rejects_empty_pages() {
        assert!(extract_article("").is_none());
        assert!(extract_article("<html><body></body></html>").is_none());
    }
}

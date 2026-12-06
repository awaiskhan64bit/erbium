//! A minimal layout and paint prototype for text documents.
//!
//! This is the layout step of ENGINE_PORTING.md ("Layout: harder, deeply
//! coupled to the DOM, no production precedent outside Servo") reduced to
//! something honest and testable: HTML goes in through html5ever, a small box
//! tree comes out, block/inline layout wraps text into lines, and a paint pass
//! fills an offscreen RGBA buffer with fixed-width glyph boxes. No WebView, no
//! CSS engine, no scripting.
//!
//! What it renders: headings, paragraphs, nested blocks, margins, line
//! wrapping, links (as colored text) on a white page.
//! What it cannot render: CSS (every element gets the same UA defaults from
//! `block_margins`), images, tables as tables, floats/flex/grid, fonts
//! (one fixed-width metric), and anything interactive.
//!
//! Entry points: `render_html(html, width) -> Canvas`, `render_file(path)`
//! (the `--miniengine <file.html>` debug flag), and `to_ppm` for the output.

use std::borrow::Cow;
use std::cell::{Ref, RefCell};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use html5ever::interface::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{parse_document, Attribute, ParseOpts, QualName};

// ---------------------------------------------------------------------------
// Fixed text metrics. One glyph cell is FONT_W x FONT_H at scale 1; a real
// engine would ask a font shaper here instead.
// ---------------------------------------------------------------------------

/// Advance width of one character at scale 1.
pub const FONT_W: usize = 8;
/// Line height of one text line at scale 1.
pub const FONT_H: usize = 16;
/// Painted glyph box inside a cell.
const GLYPH_W: usize = 6;
const GLYPH_H: usize = 11;
/// Distance from the line top to the glyph top.
const GLYPH_DY: usize = 3;
/// A page taller than this is clipped when painting so a huge document cannot
/// allocate an unbounded buffer. 8192 rows at 800 px wide is ~26 MB.
pub const MAX_CANVAS_HEIGHT: usize = 8192;

/// 8-bit RGBA.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl fmt::Debug for Rgba {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}{:02x}", self.0, self.1, self.2, self.3)
    }
}

pub const WHITE: Rgba = Rgba(255, 255, 255, 255);
pub const INK: Rgba = Rgba(0, 0, 0, 255);
/// Link text, close to the classic browser default.
pub const LINK: Rgba = Rgba(0, 0, 238, 255);

// ---------------------------------------------------------------------------
// Box tree
// ---------------------------------------------------------------------------

/// Style of one text run. `scale` multiplies the fixed metrics; color is the
/// only other property this prototype knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextStyle {
    pub scale: usize,
    pub color: Rgba,
}

impl TextStyle {
    fn for_tag(tag: &str) -> Self {
        let scale = match tag {
            "h1" => 3,
            "h2" => 2,
            _ => 1,
        };
        TextStyle { scale, color: INK }
    }

    fn link(self) -> Self {
        TextStyle { color: LINK, ..self }
    }
}

/// Fixed margins of the default UA style sheet, only the boxes this prototype
/// understands. CSS is not parsed; this table is the whole cascade.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Margins {
    pub top: usize,
    pub right: usize,
    pub bottom: usize,
    pub left: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextRun {
    pub text: String,
    pub style: TextStyle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Block(BlockBox),
    Text(TextRun),
    /// `<br>`: end the current line.
    Break,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockBox {
    /// Lowercase HTML tag name, e.g. "body", "p", "h1".
    pub tag: String,
    pub margins: Margins,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxTree {
    pub root: BlockBox,
}

fn is_block(tag: &str) -> bool {
    matches!(
        tag,
        "html"
            | "body"
            | "div"
            | "p"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "main"
            | "nav"
            | "aside"
            | "blockquote"
            | "ul"
            | "ol"
            | "li"
            | "pre"
            | "figure"
            | "figcaption"
            | "form"
            | "fieldset"
            | "table"
            | "thead"
            | "tbody"
            | "tr"
            | "td"
            | "th"
    )
}

/// Elements whose subtree never produces text boxes.
fn is_hidden(tag: &str) -> bool {
    matches!(
        tag,
        "head"
            | "title"
            | "script"
            | "style"
            | "noscript"
            | "template"
            | "meta"
            | "link"
            | "base"
            | "iframe"
            | "svg"
            | "canvas"
            | "input"
            | "button"
            | "select"
            | "textarea"
    )
}

fn block_margins(tag: &str) -> Margins {
    match tag {
        // Browser default body margin is 8 px.
        "body" => Margins { top: 8, right: 8, bottom: 8, left: 8 },
        "p" => Margins { top: 16, right: 0, bottom: 16, left: 0 },
        "h1" => Margins { top: 21, right: 0, bottom: 21, left: 0 },
        "h2" => Margins { top: 19, right: 0, bottom: 19, left: 0 },
        "h3" => Margins { top: 17, right: 0, bottom: 17, left: 0 },
        "h4" | "h5" | "h6" => Margins { top: 16, right: 0, bottom: 16, left: 0 },
        // The 40 px is the UA list padding, modeled as a left margin.
        "ul" | "ol" => Margins { top: 16, right: 0, bottom: 16, left: 40 },
        "blockquote" => Margins { top: 16, right: 40, bottom: 16, left: 40 },
        "pre" => Margins { top: 16, right: 0, bottom: 16, left: 0 },
        _ => Margins::default(),
    }
}

// ---------------------------------------------------------------------------
// HTML -> DOM, with html5ever as the parser and a tiny arena as the sink
// ---------------------------------------------------------------------------

type NodeId = usize;

enum NodeData {
    Document { children: Vec<NodeId> },
    Element { name: QualName, children: Vec<NodeId> },
    Text(String),
    Comment,
}

/// The parsed document. Node 0 is the document root; children are in document
/// order, text nodes already merged by the parser's sink contract.
pub struct Dom {
    nodes: Vec<NodeData>,
}

impl Dom {
    fn node(&self, id: NodeId) -> &NodeData {
        &self.nodes[id]
    }

    fn children(&self, id: NodeId) -> &[NodeId] {
        match &self.nodes[id] {
            NodeData::Document { children } | NodeData::Element { children, .. } => children,
            NodeData::Text(_) | NodeData::Comment => &[],
        }
    }

    fn tag(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id] {
            NodeData::Element { name, .. } => Some(&name.local),
            _ => None,
        }
    }

    fn find_first(&self, tag: &str) -> Option<NodeId> {
        (0..self.nodes.len()).find(|id| self.tag(*id) == Some(tag))
    }
}

struct Sink {
    nodes: RefCell<Vec<NodeData>>,
}

impl Sink {
    fn new() -> Self {
        Sink {
            nodes: RefCell::new(vec![NodeData::Document { children: Vec::new() }]),
        }
    }

    fn push(&self, node: NodeData) -> NodeId {
        let mut nodes = self.nodes.borrow_mut();
        nodes.push(node);
        nodes.len() - 1
    }
}

fn children_mut(node: &mut NodeData) -> Option<&mut Vec<NodeId>> {
    match node {
        NodeData::Document { children } | NodeData::Element { children, .. } => Some(children),
        NodeData::Text(_) | NodeData::Comment => None,
    }
}

fn find_parent(nodes: &[NodeData], target: NodeId) -> Option<NodeId> {
    nodes.iter().enumerate().find_map(|(id, node)| match node {
        NodeData::Document { children } | NodeData::Element { children, .. }
            if children.contains(&target) =>
        {
            Some(id)
        }
        _ => None,
    })
}

/// Append a node, merging with a preceding text node like a real DOM would.
fn append_child(nodes: &mut Vec<NodeData>, parent: NodeId, child: NodeId) {
    if let Some(parent_children) = children_mut(&mut nodes[parent]) {
        parent_children.push(child);
    }
}

fn append_text(nodes: &mut Vec<NodeData>, parent: NodeId, text: &str) {
    let last = match &nodes[parent] {
        NodeData::Document { children } | NodeData::Element { children, .. } => {
            children.last().copied()
        }
        _ => None,
    };
    if let Some(last) = last {
        if let NodeData::Text(existing) = &mut nodes[last] {
            existing.push_str(text);
            return;
        }
    }
    let id = nodes.len();
    nodes.push(NodeData::Text(text.to_string()));
    append_child(nodes, parent, id);
}

impl TreeSink for Sink {
    type Handle = NodeId;
    type Output = Dom;
    // `Ref` is the only reason this sink stores nodes behind a RefCell: the
    // trait hands out an element name borrowed from the DOM, not a copy.
    type ElemName<'a>
        = Ref<'a, QualName>
    where
        Self: 'a;

    fn finish(self) -> Dom {
        Dom { nodes: self.nodes.into_inner() }
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> NodeId {
        0
    }

    fn elem_name<'a>(&'a self, target: &'a NodeId) -> Self::ElemName<'a> {
        Ref::map(self.nodes.borrow(), |nodes| match &nodes[*target] {
            NodeData::Element { name, .. } => name,
            _ => panic!("elem_name called on a non-element"),
        })
    }

    fn create_element(
        &self,
        name: QualName,
        _attrs: Vec<Attribute>,
        _flags: ElementFlags,
    ) -> NodeId {
        self.push(NodeData::Element { name, children: Vec::new() })
    }

    fn create_comment(&self, _text: StrTendril) -> NodeId {
        self.push(NodeData::Comment)
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> NodeId {
        self.push(NodeData::Comment)
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        let mut nodes = self.nodes.borrow_mut();
        match child {
            NodeOrText::AppendNode(id) => append_child(&mut nodes, *parent, id),
            NodeOrText::AppendText(text) => append_text(&mut nodes, *parent, &text),
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &NodeId,
        prev_element: &NodeId,
        child: NodeOrText<NodeId>,
    ) {
        if find_parent(&self.nodes.borrow(), *element).is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
    }

    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        // Template contents are not modeled; the parser's children land
        // directly under the template element instead.
        *target
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        let mut nodes = self.nodes.borrow_mut();
        let Some(parent) = find_parent(&nodes, *sibling) else {
            return;
        };
        match new_node {
            NodeOrText::AppendNode(id) => {
                if let Some(old) = find_parent(&nodes, id) {
                    if let Some(children) = children_mut(&mut nodes[old]) {
                        children.retain(|child| *child != id);
                    }
                }
                if let Some(children) = children_mut(&mut nodes[parent]) {
                    if let Some(pos) = children.iter().position(|child| *child == *sibling) {
                        children.insert(pos, id);
                    }
                }
            }
            NodeOrText::AppendText(text) => {
                let previous = match &nodes[parent] {
                    NodeData::Document { children } | NodeData::Element { children, .. } => {
                        children
                            .iter()
                            .position(|child| *child == *sibling)
                            .and_then(|pos| pos.checked_sub(1))
                            .map(|pos| children[pos])
                    }
                    _ => None,
                };
                if let Some(previous) = previous {
                    if let NodeData::Text(existing) = &mut nodes[previous] {
                        existing.push_str(&text);
                        return;
                    }
                }
                let id = nodes.len();
                nodes.push(NodeData::Text(text.to_string()));
                if let Some(children) = children_mut(&mut nodes[parent]) {
                    if let Some(pos) = children.iter().position(|child| *child == *sibling) {
                        children.insert(pos, id);
                    }
                }
            }
        }
    }

    fn add_attrs_if_missing(&self, _target: &NodeId, _attrs: Vec<Attribute>) {}

    fn remove_from_parent(&self, target: &NodeId) {
        let mut nodes = self.nodes.borrow_mut();
        if let Some(parent) = find_parent(&nodes, *target) {
            if let Some(children) = children_mut(&mut nodes[parent]) {
                children.retain(|child| child != target);
            }
        }
    }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        let mut nodes = self.nodes.borrow_mut();
        let moved = match &mut nodes[*node] {
            NodeData::Document { children } | NodeData::Element { children, .. } => {
                std::mem::take(children)
            }
            NodeData::Text(_) | NodeData::Comment => return,
        };
        for child in moved {
            append_child(&mut nodes, *new_parent, child);
        }
    }
}

/// Parse an HTML string into the small arena DOM. Never fails: html5ever
/// implements the HTML error-recovery algorithm.
pub fn parse_html(html: &str) -> Dom {
    parse_document(Sink::new(), ParseOpts::default()).one(html)
}

// ---------------------------------------------------------------------------
// DOM -> box tree
// ---------------------------------------------------------------------------

/// Collapse runs of whitespace to one space and trim the ends, like HTML.
fn collapse_ws(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            pending_space = true;
        } else {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
        }
    }
    out
}

fn build_block(dom: &Dom, id: NodeId, tag: &str) -> BlockBox {
    let style = TextStyle::for_tag(tag);
    let mut items = Vec::new();
    for &child in dom.children(id) {
        collect(dom, child, style, &mut items);
    }
    BlockBox { tag: tag.to_string(), margins: block_margins(tag), items }
}

fn collect(dom: &Dom, id: NodeId, style: TextStyle, out: &mut Vec<Item>) {
    match dom.node(id) {
        NodeData::Text(text) => {
            let text = collapse_ws(text);
            if !text.is_empty() {
                out.push(Item::Text(TextRun { text, style }));
            }
        }
        NodeData::Document { .. } => {
            for &child in dom.children(id) {
                collect(dom, child, style, out);
            }
        }
        NodeData::Comment => {}
        NodeData::Element { name, .. } => {
            let tag: &str = &name.local;
            if is_hidden(tag) {
                return;
            }
            match tag {
                "br" => out.push(Item::Break),
                _ if is_block(tag) => out.push(Item::Block(build_block(dom, id, tag))),
                "a" => {
                    for &child in dom.children(id) {
                        collect(dom, child, style.link(), out);
                    }
                }
                _ => {
                    // Inline element (span, b, em, code, ...): keep the text,
                    // ignore the tag.
                    for &child in dom.children(id) {
                        collect(dom, child, style, out);
                    }
                }
            }
        }
    }
}

/// Turn the parsed document into a box tree rooted at `<body>` (or `<html>`,
/// or the document itself for fragments without either).
pub fn build_box_tree(dom: &Dom) -> BoxTree {
    let root = dom
        .find_first("body")
        .or_else(|| dom.find_first("html"))
        .unwrap_or(0);
    let tag = dom.tag(root).unwrap_or("document").to_string();
    BoxTree { root: build_block(dom, root, &tag) }
}

// ---------------------------------------------------------------------------
// Layout: block flow with margins, inline text wrapped into lines
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// One block after layout. Kept for tests and debugging; the painter only
/// needs the text lines.
#[derive(Debug)]
pub struct PlacedBlock {
    #[allow(dead_code)] // read by tests
    pub tag: String,
    #[allow(dead_code)] // read by tests
    pub rect: Rect,
}

#[derive(Debug)]
pub struct PlacedRun {
    /// Absolute x position of the run's first glyph.
    pub x: usize,
    pub text: String,
    pub style: TextStyle,
}

#[derive(Debug)]
pub struct PlacedLine {
    pub rect: Rect,
    pub runs: Vec<PlacedRun>,
}

#[derive(Debug)]
pub struct Layout {
    pub width: usize,
    pub height: usize,
    pub blocks: Vec<PlacedBlock>,
    pub lines: Vec<PlacedLine>,
}

/// Lay out a box tree in a viewport of `viewport_width` px.
pub fn layout(tree: &BoxTree, viewport_width: usize) -> Layout {
    let mut out = Layout {
        width: viewport_width.max(1),
        height: 0,
        blocks: Vec::new(),
        lines: Vec::new(),
    };
    let mut cursor = 0;
    layout_block(&tree.root, 0, out.width, &mut cursor, &mut out);
    out.height = cursor;
    out
}

fn layout_block(
    block: &BlockBox,
    x: usize,
    available: usize,
    cursor: &mut usize,
    out: &mut Layout,
) {
    *cursor += block.margins.top;
    let content_x = x + block.margins.left;
    let content_w = available
        .saturating_sub(block.margins.left + block.margins.right)
        .max(1);
    let top = *cursor;

    let mut pending: Vec<TextRun> = Vec::new();
    for item in &block.items {
        match item {
            Item::Text(run) => pending.push(run.clone()),
            Item::Break => {
                flush_runs(&mut pending, content_x, content_w, cursor, out);
                *cursor += FONT_H;
            }
            Item::Block(child) => {
                flush_runs(&mut pending, content_x, content_w, cursor, out);
                layout_block(child, content_x, content_w, cursor, out);
            }
        }
    }
    flush_runs(&mut pending, content_x, content_w, cursor, out);

    out.blocks.push(PlacedBlock {
        tag: block.tag.clone(),
        rect: Rect { x: content_x, y: top, w: content_w, h: *cursor - top },
    });
    *cursor += block.margins.bottom;
}

fn flush_runs(
    runs: &mut Vec<TextRun>,
    x: usize,
    max_w: usize,
    cursor: &mut usize,
    out: &mut Layout,
) {
    if runs.is_empty() {
        return;
    }
    for line in wrap(runs, x, max_w) {
        let scale = line.iter().map(|run| run.style.scale).max().unwrap_or(1);
        let height = FONT_H * scale;
        out.lines.push(PlacedLine {
            rect: Rect { x, y: *cursor, w: max_w, h: height },
            runs: line,
        });
        *cursor += height;
    }
    runs.clear();
}

/// Greedy word wrapping over styled runs. Words are never split unless a
/// single word is wider than the line, in which case it is hard-broken.
fn wrap(runs: &[TextRun], x: usize, max_w: usize) -> Vec<Vec<PlacedRun>> {
    let mut lines: Vec<Vec<PlacedRun>> = Vec::new();
    let mut line: Vec<PlacedRun> = Vec::new();
    let mut line_w = 0usize;

    for run in runs {
        let advance = FONT_W * run.style.scale;
        for word in run.text.split_whitespace() {
            let word_w = word.chars().count() * advance;
            let space_w = if line.is_empty() { 0 } else { FONT_W };

            if word_w > max_w {
                if !line.is_empty() {
                    lines.push(std::mem::take(&mut line));
                }
                let per_line = (max_w / advance).max(1);
                let chars: Vec<char> = word.chars().collect();
                let mut start = 0;
                while chars.len() - start > per_line {
                    let text: String = chars[start..start + per_line].iter().collect();
                    lines.push(vec![PlacedRun { x, text, style: run.style }]);
                    start += per_line;
                }
                let text: String = chars[start..].iter().collect();
                line_w = text.chars().count() * advance;
                line.push(PlacedRun { x, text, style: run.style });
                continue;
            }

            if !line.is_empty() && line_w + space_w + word_w > max_w {
                lines.push(std::mem::take(&mut line));
                line_w = 0;
            }

            let space = if line.is_empty() { 0 } else { space_w };
            if let Some(last) = line.last_mut() {
                if last.style == run.style {
                    last.text.push(' ');
                    last.text.push_str(word);
                } else {
                    line.push(PlacedRun {
                        x: x + line_w + space,
                        text: word.to_string(),
                        style: run.style,
                    });
                }
            } else {
                line.push(PlacedRun { x, text: word.to_string(), style: run.style });
            }
            line_w += space + word_w;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

// ---------------------------------------------------------------------------
// Paint: RGBA buffer, fixed-width glyph boxes
// ---------------------------------------------------------------------------

pub struct Canvas {
    pub width: usize,
    pub height: usize,
    /// RGBA, row-major, `width * height * 4` bytes.
    pub pixels: Vec<u8>,
}

impl Canvas {
    fn new(width: usize, height: usize) -> Self {
        Canvas { width, height, pixels: vec![0; width * height * 4] }
    }

    pub fn fill(&mut self, color: Rgba) {
        for px in self.pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&[color.0, color.1, color.2, color.3]);
        }
    }

    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: Rgba) {
        let x_end = (x + w).min(self.width);
        let y_end = (y + h).min(self.height);
        for row in y..y_end {
            for col in x..x_end {
                let i = (row * self.width + col) * 4;
                self.pixels[i..i + 4].copy_from_slice(&[color.0, color.1, color.2, color.3]);
            }
        }
    }

    #[cfg(test)]
    pub fn pixel(&self, x: usize, y: usize) -> Rgba {
        let i = (y * self.width + x) * 4;
        Rgba(self.pixels[i], self.pixels[i + 1], self.pixels[i + 2], self.pixels[i + 3])
    }
}

/// Paint a laid-out page onto a white canvas. Lines past
/// `MAX_CANVAS_HEIGHT` are clipped, not lost from the layout.
pub fn paint(layout: &Layout) -> Canvas {
    let height = layout.height.min(MAX_CANVAS_HEIGHT).max(1);
    let mut canvas = Canvas::new(layout.width, height);
    canvas.fill(WHITE);
    for line in &layout.lines {
        for run in &line.runs {
            let advance = FONT_W * run.style.scale;
            let glyph_w = GLYPH_W * run.style.scale;
            let glyph_h = GLYPH_H * run.style.scale;
            let glyph_y = line.rect.y + GLYPH_DY * run.style.scale;
            for (i, ch) in run.text.chars().enumerate() {
                if ch.is_whitespace() {
                    continue;
                }
                canvas.fill_rect(
                    run.x + i * advance,
                    glyph_y,
                    glyph_w,
                    glyph_h,
                    run.style.color,
                );
            }
        }
    }
    canvas
}

/// Encode a canvas as binary PPM (P6). Alpha is dropped.
pub fn to_ppm(canvas: &Canvas) -> Vec<u8> {
    let mut out = format!("P6\n{} {}\n255\n", canvas.width, canvas.height).into_bytes();
    out.reserve(canvas.width * canvas.height * 3);
    for px in canvas.pixels.chunks_exact(4) {
        out.extend_from_slice(&px[..3]);
    }
    out
}

/// Parse, lay out and paint an HTML string at a given viewport width.
pub fn render_html(html: &str, width: usize) -> Canvas {
    let dom = parse_html(html);
    let tree = build_box_tree(&dom);
    let laid_out = layout(&tree, width);
    paint(&laid_out)
}

/// Read an HTML file, render it at 800 px wide, and write `<name>.ppm` next to
/// it. Returns the output path.
pub fn render_file(input: &Path) -> io::Result<PathBuf> {
    let html = fs::read_to_string(input)?;
    let canvas = render_html(&html, 800);
    let output = input.with_extension("ppm");
    fs::write(&output, to_ppm(&canvas))?;
    Ok(output)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn layout_html(html: &str, width: usize) -> Layout {
        layout(&build_box_tree(&parse_html(html)), width)
    }

    fn block<'a>(layout: &'a Layout, tag: &str) -> &'a PlacedBlock {
        layout
            .blocks
            .iter()
            .find(|block| block.tag == tag)
            .unwrap_or_else(|| panic!("no {tag} block in {:?}", layout.blocks))
    }

    fn lines_in<'a>(layout: &'a Layout, block: &PlacedBlock) -> Vec<&'a PlacedLine> {
        layout
            .lines
            .iter()
            .filter(|line| line.rect.y >= block.rect.y && line.rect.y < block.rect.y + block.rect.h)
            .collect()
    }

    #[test]
    fn block_width_is_viewport_minus_margins() {
        let layout = layout_html("<p>hello</p>", 800);
        let body = block(&layout, "body");
        assert_eq!((body.rect.x, body.rect.w), (8, 800 - 16));
        let p = block(&layout, "p");
        assert_eq!((p.rect.x, p.rect.w), (8, 800 - 16));
    }

    #[test]
    fn nested_blocks_shrink_by_their_margins() {
        let layout = layout_html("<ul><li>item</li></ul>", 800);
        let ul = block(&layout, "ul");
        assert_eq!((ul.rect.x, ul.rect.w), (8 + 40, 800 - 16 - 40));
        let li = block(&layout, "li");
        assert_eq!((li.rect.x, li.rect.w), (ul.rect.x, ul.rect.w));
    }

    #[test]
    fn margins_separate_blocks_vertically() {
        let layout = layout_html("<p>a</p><p>b</p>", 400);
        let paragraphs: Vec<_> = layout.blocks.iter().filter(|b| b.tag == "p").collect();
        assert_eq!(paragraphs.len(), 2);
        let (first, second) = (paragraphs[0], paragraphs[1]);
        // Second p starts after first content plus both 16 px margins.
        assert_eq!(second.rect.y, first.rect.y + first.rect.h + 16 + 16);
    }

    #[test]
    fn long_text_wraps_at_word_boundaries() {
        // 100 px viewport -> body content 84 px -> 10 characters per line.
        let layout = layout_html("<p>one two three</p>", 100);
        let p = block(&layout, "p");
        let lines = lines_in(&layout, p);
        let texts: Vec<String> = lines
            .iter()
            .map(|line| {
                line.runs
                    .iter()
                    .map(|run| run.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        assert_eq!(texts, vec!["one two", "three"]);
    }

    #[test]
    fn no_line_is_wider_than_the_content_box() {
        let layout = layout_html(&format!("<p>{}</p>", "lorem ipsum ".repeat(40)), 320);
        let p = block(&layout, "p");
        assert!(lines_in(&layout, p).len() > 1);
        for line in lines_in(&layout, p) {
            let right = line
                .runs
                .iter()
                .map(|run| run.x - line.rect.x + run.text.chars().count() * FONT_W * run.style.scale)
                .max()
                .unwrap_or(0);
            assert!(right <= p.rect.w, "line {right} px wide > {} px", p.rect.w);
        }
    }

    #[test]
    fn overlong_words_are_hard_broken() {
        let layout = layout_html("<p>abcdefghijklmno</p>", 100);
        let p = block(&layout, "p");
        let texts: Vec<String> = lines_in(&layout, p)
            .iter()
            .flat_map(|line| line.runs.iter().map(|run| run.text.clone()))
            .collect();
        assert_eq!(texts, vec!["abcdefghij", "klmno"]);
    }

    #[test]
    fn headings_are_larger_than_body_text() {
        let layout = layout_html("<h1>Title</h1><p>body</p>", 400);
        let heading = block(&layout, "h1");
        let paragraph = block(&layout, "p");
        assert!(heading.rect.h >= FONT_H * 3);
        assert!(paragraph.rect.h >= FONT_H);
        assert!(heading.rect.h > paragraph.rect.h);
    }

    #[test]
    fn scripts_and_styles_produce_no_text() {
        let layout = layout_html("<p>kept</p><script>var x = 1;</script><style>p{}</style>", 400);
        let text: String = layout
            .lines
            .iter()
            .flat_map(|line| line.runs.iter().map(|run| run.text.as_str()))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(text, "kept");
    }

    #[test]
    fn paint_is_white_page_with_black_text() {
        let canvas = render_html("<p>Hi</p>", 200);
        assert_eq!(canvas.pixel(0, 0), WHITE);
        assert!(canvas
            .pixels
            .chunks_exact(4)
            .any(|px| px[..3] == [0, 0, 0]));
    }

    #[test]
    fn links_paint_in_link_color() {
        let canvas = render_html("<p>plain <a href=\"#\">link</a></p>", 200);
        assert!(canvas
            .pixels
            .chunks_exact(4)
            .any(|px| px[..3] == [LINK.0, LINK.1, LINK.2]));
        assert!(canvas
            .pixels
            .chunks_exact(4)
            .any(|px| px[..3] == [0, 0, 0]));
    }

    #[test]
    fn canvas_height_is_the_laid_out_height() {
        let layout = layout_html("<p>one</p><p>two</p>", 300);
        let canvas = render_html("<p>one</p><p>two</p>", 300);
        assert_eq!(canvas.width, 300);
        assert_eq!(canvas.height, layout.height.min(MAX_CANVAS_HEIGHT).max(1));
    }

    #[test]
    fn ppm_header_matches_the_canvas() {
        let canvas = render_html("<p>ppm</p>", 120);
        let ppm = to_ppm(&canvas);
        let header = format!("P6\n{} {}\n255\n", canvas.width, canvas.height);
        assert!(ppm.starts_with(header.as_bytes()));
        assert_eq!(ppm.len(), header.len() + canvas.width * canvas.height * 3);
    }

    #[test]
    fn empty_document_still_paints() {
        let canvas = render_html("", 100);
        // html5ever always builds html/head/body, so the body margins alone
        // give the page height; the point is that painting never panics or
        // produces a zero-sized buffer.
        assert!(canvas.height >= 1);
        assert_eq!(canvas.pixel(0, 0), WHITE);
    }
}

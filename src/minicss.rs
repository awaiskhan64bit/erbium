//! A tiny CSS style resolver over an html5ever DOM.
//!
//! This is a prototype for the "text and style" rung of the Rust engine ladder
//! in `ENGINE_PORTING.md`, not a browser style engine. It parses a stylesheet
//! with `cssparser`, parses HTML with `html5ever`, matches simple selectors
//! (tag, class, id, descendant), and cascades four properties: `color`,
//! `font-weight`, `display` and `margin`.
//!
//! Deliberately out of scope: child/sibling combinators, pseudo-classes,
//! attribute selectors, at-rules, `!important`, inline `style`, and every
//! property outside the four above.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use cssparser::{Delimiter, Parser, Token};
use html5ever::interface::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{parse_document, Attribute, LocalName, Namespace, ParseOpts, QualName};

// ---------------------------------------------------------------------------
// Stylesheet model
// ---------------------------------------------------------------------------

/// A parsed stylesheet: rules in source order, each with its selectors and
/// declarations.
#[derive(Debug, Default, Clone)]
pub struct Stylesheet {
    rules: Vec<Rule>,
}

#[derive(Debug, Clone)]
struct Rule {
    selectors: Vec<Selector>,
    declarations: Vec<Declaration>,
}

/// `(ids, classes, tags)`, compared lexicographically like the CSS spec.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Specificity {
    ids: u16,
    classes: u16,
    tags: u16,
}

/// One selector, left to right, with descendant combinators only.
#[derive(Debug, Clone, Default)]
struct Selector {
    compounds: Vec<Compound>,
}

impl Selector {
    fn specificity(&self) -> Specificity {
        let mut specificity = Specificity::default();
        for compound in &self.compounds {
            if compound.id.is_some() {
                specificity.ids += 1;
            }
            specificity.classes += compound.classes.len() as u16;
            if compound.tag.is_some() {
                specificity.tags += 1;
            }
        }
        specificity
    }
}

/// A simple selector such as `p.note#lead`.
#[derive(Debug, Clone, Default)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
}

impl Compound {
    fn is_empty(&self) -> bool {
        self.tag.is_none() && self.id.is_none() && self.classes.is_empty()
    }
}

#[derive(Debug, Clone)]
enum Declaration {
    Color(String),
    FontWeight(u16),
    Display(String),
    Margin([f32; 4]),
}

impl Stylesheet {
    /// Parse a stylesheet. Invalid rules and declarations are skipped, like a
    /// browser's error recovery, and unsupported syntax is dropped rather than
    /// guessed at.
    pub fn parse(css: &str) -> Stylesheet {
        let mut parser = Parser::new(css);
        let mut sheet = Stylesheet::default();

        while !parser.is_exhausted() {
            let mut builder = SelectorBuilder::default();
            let mut at_rule = false;
            let mut saw_block = false;

            loop {
                let token = match parser.next_including_whitespace_and_comments() {
                    Ok(token) => token,
                    Err(_) => break,
                };
                match token {
                    Token::CurlyBracketBlock => {
                        saw_block = true;
                        break;
                    }
                    Token::AtKeyword(_) => at_rule = true,
                    // `@import ...;` has no block: drop it and keep parsing.
                    Token::Semicolon if at_rule => break,
                    _ => builder.token(token),
                }
            }

            if !saw_block {
                if at_rule {
                    continue;
                }
                break;
            }

            builder.finish_selector();

            if at_rule {
                // At-rules are unsupported: consume the block and move on.
                let _ = parser.parse_nested_block(|input| {
                    while input.next().is_ok() {}
                    Ok::<(), cssparser::ParseError<()>>(())
                });
                continue;
            }

            let declarations = parser
                .parse_nested_block(|input| Ok::<_, cssparser::ParseError<()>>(parse_declarations(input)))
                .unwrap_or_default();

            if !builder.selectors.is_empty() && !declarations.is_empty() {
                sheet.rules.push(Rule {
                    selectors: builder.selectors,
                    declarations,
                });
            }
        }

        sheet
    }
}

/// Accumulates selector tokens until a rule's `{` block.
struct SelectorBuilder {
    selectors: Vec<Selector>,
    compounds: Vec<Compound>,
    current: Compound,
    expect_class: bool,
    valid: bool,
}

impl Default for SelectorBuilder {
    fn default() -> Self {
        SelectorBuilder {
            selectors: Vec::new(),
            compounds: Vec::new(),
            current: Compound::default(),
            expect_class: false,
            valid: true,
        }
    }
}

impl SelectorBuilder {
    fn token(&mut self, token: &Token) {
        if self.expect_class && !matches!(token, Token::Ident(_)) {
            self.valid = false;
            self.expect_class = false;
        }

        match token {
            Token::Ident(name) => {
                if self.expect_class {
                    self.current.classes.push(name.to_string());
                    self.expect_class = false;
                } else if self.current.tag.is_none() {
                    // HTML tag names are case-insensitive.
                    self.current.tag = Some(name.to_ascii_lowercase());
                } else {
                    self.valid = false;
                }
            }
            Token::IDHash(id) => self.current.id = Some(id.to_string()),
            Token::Delim('.') => self.expect_class = true,
            // Universal selector: matches any tag, which is our default.
            Token::Delim('*') => {}
            Token::WhiteSpace(_) => self.push_compound(),
            Token::Comma => self.finish_selector(),
            // Comments are ignored; every other token (pseudo-class colon,
            // child combinator, attribute block, ...) is unsupported.
            Token::Comment(_) => {}
            Token::Semicolon if self.current.is_empty() && self.compounds.is_empty() => {}
            _ => self.valid = false,
        }
    }

    fn push_compound(&mut self) {
        if !self.current.is_empty() {
            let compound = std::mem::take(&mut self.current);
            self.compounds.push(compound);
        }
    }

    fn finish_selector(&mut self) {
        self.push_compound();
        if self.valid && !self.compounds.is_empty() {
            self.selectors.push(Selector {
                compounds: std::mem::take(&mut self.compounds),
            });
        } else {
            self.compounds.clear();
        }
        self.valid = true;
        self.expect_class = false;
    }
}

fn parse_declarations(input: &mut Parser) -> Vec<Declaration> {
    let mut declarations = Vec::new();

    while !input.is_exhausted() {
        if input.try_parse(|input| input.expect_semicolon()).is_ok() {
            continue;
        }

        let name = match input.expect_ident() {
            Ok(name) => name.to_ascii_lowercase(),
            Err(_) => {
                skip_value(input);
                continue;
            }
        };

        if input.expect_colon().is_err() {
            skip_value(input);
            continue;
        }

        let declaration = input
            .parse_until_before(Delimiter::Semicolon, |input| {
                let declaration = parse_declaration(&name, input);
                // parse_until_before requires the whole value to be consumed.
                while input.next().is_ok() {}
                Ok::<_, cssparser::ParseError<()>>(declaration)
            })
            .ok()
            .flatten();

        if let Some(declaration) = declaration {
            declarations.push(declaration);
        }
    }

    declarations
}

fn skip_value(input: &mut Parser) {
    let _ = input.parse_until_before(Delimiter::Semicolon, |input| {
        while input.next().is_ok() {}
        Ok::<(), cssparser::ParseError<()>>(())
    });
}

fn parse_declaration(name: &str, input: &mut Parser) -> Option<Declaration> {
    match name {
        "color" => input.next().ok().and_then(color_value).map(Declaration::Color),
        "font-weight" => input
            .next()
            .ok()
            .and_then(font_weight_value)
            .map(Declaration::FontWeight),
        "display" => input
            .next()
            .ok()
            .and_then(ident_value)
            .map(Declaration::Display),
        "margin" => {
            let mut lengths = Vec::new();
            while let Ok(token) = input.next() {
                lengths.push(length_value(token)?);
            }
            margin_shorthand(&lengths).map(Declaration::Margin)
        }
        _ => None,
    }
}

fn ident_value(token: &Token) -> Option<String> {
    match token {
        Token::Ident(value) => Some(value.to_ascii_lowercase()),
        _ => None,
    }
}

fn color_value(token: &Token) -> Option<String> {
    match token {
        Token::Ident(value) => Some(value.to_ascii_lowercase()),
        Token::Hash(value) | Token::IDHash(value) => Some(format!("#{value}")),
        _ => None,
    }
}

fn font_weight_value(token: &Token) -> Option<u16> {
    match token {
        Token::Ident(value) => match &**value {
            "normal" => Some(400),
            "bold" => Some(700),
            _ => None,
        },
        // CSS accepts 1..=1000; keep the common 100..=900 range honest here.
        Token::Number {
            int_value: Some(value),
            ..
        } if (1..=1000).contains(value) => Some(*value as u16),
        _ => None,
    }
}

/// Only `0` and `px` lengths are supported.
fn length_value(token: &Token) -> Option<f32> {
    match token {
        Token::Number { value, .. } if *value == 0.0 => Some(0.0),
        Token::Dimension { value, unit, .. } if unit.eq_ignore_ascii_case("px") => Some(*value),
        _ => None,
    }
}

fn margin_shorthand(values: &[f32]) -> Option<[f32; 4]> {
    match *values {
        [all] => Some([all; 4]),
        [vertical, horizontal] => Some([vertical, horizontal, vertical, horizontal]),
        [top, horizontal, bottom] => Some([top, horizontal, bottom, horizontal]),
        [top, right, bottom, left] => Some([top, right, bottom, left]),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// DOM (html5ever TreeSink)
// ---------------------------------------------------------------------------

type Handle = Rc<Node>;

struct Node {
    name: QualName,
    attrs: RefCell<Vec<Attribute>>,
    children: RefCell<Vec<Handle>>,
    parent: RefCell<Option<Weak<Node>>>,
}

fn synthetic_name(name: &str) -> QualName {
    QualName::new(None, Namespace::from(""), LocalName::from(name))
}

fn new_node(name: QualName, attrs: Vec<Attribute>) -> Handle {
    Rc::new(Node {
        name,
        attrs: RefCell::new(attrs),
        children: RefCell::new(Vec::new()),
        parent: RefCell::new(None),
    })
}

/// Minimal tree sink: elements, attributes and children. Text, comments and
/// doctypes are not stored because selector matching never looks at them.
struct Sink {
    document: Handle,
}

impl TreeSink for Sink {
    type Handle = Handle;
    type Output = Handle;
    type ElemName<'a> = &'a QualName;

    fn finish(self) -> Self::Output {
        self.document
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Self::Handle {
        self.document.clone()
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> Self::ElemName<'a> {
        &target.name
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        _flags: ElementFlags,
    ) -> Self::Handle {
        // shortcut: template contents are not separated into their own
        // fragment; upgrade if template descendants must be matched.
        new_node(name, attrs)
    }

    fn create_comment(&self, _text: StrTendril) -> Self::Handle {
        new_node(synthetic_name("#comment"), Vec::new())
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> Self::Handle {
        new_node(synthetic_name("#pi"), Vec::new())
    }

    fn append(&self, parent: &Self::Handle, child: NodeOrText<Self::Handle>) {
        // Text nodes are intentionally dropped: `append` for text is a no-op.
        if let NodeOrText::AppendNode(child) = child {
            append_node(parent, child);
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: NodeOrText<Self::Handle>,
    ) {
        if element.parent.borrow().is_some() {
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

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        // shortcut: see create_element.
        target.clone()
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        Rc::ptr_eq(x, y)
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Self::Handle, new_node: NodeOrText<Self::Handle>) {
        let NodeOrText::AppendNode(new_node) = new_node else {
            return;
        };
        let parent = sibling
            .parent
            .borrow()
            .as_ref()
            .and_then(Weak::upgrade);
        let Some(parent) = parent else {
            return;
        };

        detach(&new_node);
        *new_node.parent.borrow_mut() = Some(Rc::downgrade(&parent));

        let mut children = parent.children.borrow_mut();
        match children.iter().position(|child| Rc::ptr_eq(child, sibling)) {
            Some(index) => children.insert(index, new_node),
            None => children.push(new_node),
        }
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<Attribute>) {
        let mut existing = target.attrs.borrow_mut();
        for attr in attrs {
            if !existing.iter().any(|old| old.name == attr.name) {
                existing.push(attr);
            }
        }
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        detach(target);
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        let children: Vec<_> = node.children.borrow_mut().drain(..).collect();
        for child in children {
            *child.parent.borrow_mut() = Some(Rc::downgrade(new_parent));
            new_parent.children.borrow_mut().push(child);
        }
    }
}

fn append_node(parent: &Handle, child: Handle) {
    detach(&child);
    *child.parent.borrow_mut() = Some(Rc::downgrade(parent));
    parent.children.borrow_mut().push(child);
}

fn detach(node: &Handle) {
    let old_parent = node
        .parent
        .borrow_mut()
        .take()
        .and_then(|parent| parent.upgrade());
    if let Some(old_parent) = old_parent {
        old_parent
            .children
            .borrow_mut()
            .retain(|child| !Rc::ptr_eq(child, node));
    }
}

// ---------------------------------------------------------------------------
// Matching and cascade
// ---------------------------------------------------------------------------

/// A parsed document. Only element structure is kept.
pub struct Dom {
    document: Handle,
}

/// A handle to one element in a [`Dom`].
#[derive(Clone)]
pub struct Element {
    node: Handle,
}

/// The four properties this prototype computes.
#[derive(Debug, Clone, PartialEq)]
pub struct ComputedStyle {
    pub color: String,
    pub font_weight: u16,
    pub display: String,
    pub margin: [f32; 4],
}

impl Default for ComputedStyle {
    fn default() -> Self {
        ComputedStyle {
            color: "black".to_string(),
            font_weight: 400,
            display: "inline".to_string(),
            margin: [0.0; 4],
        }
    }
}

impl ComputedStyle {
    /// `color` and `font-weight` inherit; `display` and `margin` reset to
    /// their initial values on every element.
    fn inherit_from(parent: Option<&ComputedStyle>) -> Self {
        let mut style = ComputedStyle::default();
        if let Some(parent) = parent {
            style.color = parent.color.clone();
            style.font_weight = parent.font_weight;
        }
        style
    }

    fn apply(&mut self, declaration: &Declaration) {
        match declaration {
            Declaration::Color(value) => self.color = value.clone(),
            Declaration::FontWeight(value) => self.font_weight = *value,
            Declaration::Display(value) => self.display = value.clone(),
            Declaration::Margin(value) => self.margin = *value,
        }
    }
}

/// Parse an HTML document into a [`Dom`].
pub fn parse_html(html: &str) -> Dom {
    let sink = Sink {
        document: new_node(synthetic_name("#document"), Vec::new()),
    };
    let document = parse_document(sink, ParseOpts::default()).one(html);
    Dom { document }
}

impl Dom {
    /// First element whose `id` attribute equals `id`, in document order.
    pub fn find_by_id(&self, id: &str) -> Option<Element> {
        fn walk(node: &Handle, id: &str) -> Option<Handle> {
            let is_match = node
                .attrs
                .borrow()
                .iter()
                .any(|attr| &*attr.name.local == "id" && &*attr.value == id);
            if is_match {
                return Some(node.clone());
            }
            for child in node.children.borrow().iter() {
                if let Some(found) = walk(child, id) {
                    return Some(found);
                }
            }
            None
        }

        walk(&self.document, id).map(|node| Element { node })
    }
}

impl Element {
    pub fn tag_name(&self) -> String {
        self.node.name.local.to_string()
    }

    pub fn attr(&self, name: &str) -> Option<String> {
        self.node
            .attrs
            .borrow()
            .iter()
            .find(|attr| &*attr.name.local == name)
            .map(|attr| attr.value.to_string())
    }

    pub fn parent_element(&self) -> Option<Element> {
        self.node
            .parent
            .borrow()
            .as_ref()
            .and_then(Weak::upgrade)
            .map(|node| Element { node })
    }

    /// Compute this element's style: inherited values from the parent, then
    /// matching declarations in cascade order (specificity, then source order).
    pub fn computed_style(&self, sheet: &Stylesheet) -> ComputedStyle {
        let parent = self.parent_element().map(|parent| parent.computed_style(sheet));
        let mut style = ComputedStyle::inherit_from(parent.as_ref());

        let mut matched: Vec<(Specificity, usize, usize, &Declaration)> = Vec::new();
        for (rule_index, rule) in sheet.rules.iter().enumerate() {
            let specificity = rule
                .selectors
                .iter()
                .filter(|selector| self.matches(selector))
                .map(Selector::specificity)
                .max();
            if let Some(specificity) = specificity {
                for (declaration_index, declaration) in rule.declarations.iter().enumerate() {
                    matched.push((specificity, rule_index, declaration_index, declaration));
                }
            }
        }

        matched.sort_by_key(|(specificity, rule, declaration, _)| {
            (*specificity, *rule, *declaration)
        });
        for (_, _, _, declaration) in matched {
            style.apply(declaration);
        }

        style
    }

    fn matches(&self, selector: &Selector) -> bool {
        let mut compounds = selector.compounds.iter().rev();
        let Some(rightmost) = compounds.next() else {
            return false;
        };
        if !self.matches_compound(rightmost) {
            return false;
        }

        let mut ancestor = self.parent_element();
        for compound in compounds {
            let mut found = false;
            while let Some(node) = ancestor {
                if node.matches_compound(compound) {
                    ancestor = node.parent_element();
                    found = true;
                    break;
                }
                ancestor = node.parent_element();
            }
            if !found {
                return false;
            }
        }
        true
    }

    fn matches_compound(&self, compound: &Compound) -> bool {
        if let Some(tag) = &compound.tag {
            if &self.tag_name() != tag {
                return false;
            }
        }
        if let Some(id) = &compound.id {
            if self.attr("id").as_deref() != Some(id.as_str()) {
                return false;
            }
        }
        if !compound.classes.is_empty() {
            let classes = self.attr("class").unwrap_or_default();
            for class in &compound.classes {
                if !classes.split_ascii_whitespace().any(|value| value == class) {
                    return false;
                }
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn style(html: &str, css: &str, id: &str) -> ComputedStyle {
        let dom = parse_html(html);
        let sheet = Stylesheet::parse(css);
        dom.find_by_id(id)
            .expect("element with the given id")
            .computed_style(&sheet)
    }

    #[test]
    fn specificity_beats_source_order() {
        let html = r#"<p id="lead" class="note">x</p>"#;
        let tag_first = "p { color: red; } .note { color: green; } #lead { color: blue; }";
        let id_first = "#lead { color: blue; } .note { color: green; } p { color: red; }";

        assert_eq!(style(html, tag_first, "lead").color, "blue");
        assert_eq!(style(html, id_first, "lead").color, "blue");
    }

    #[test]
    fn class_beats_tag_regardless_of_order() {
        let html = r#"<p id="x" class="note">x</p>"#;
        let css = ".note { color: green; } p { color: red; }";
        assert_eq!(style(html, css, "x").color, "green");
    }

    #[test]
    fn cascade_order_later_rule_wins_at_equal_specificity() {
        let css = ".a { color: red; } .a { color: green; }";
        let html = r#"<div id="x" class="a"></div>"#;
        assert_eq!(style(html, css, "x").color, "green");
    }

    #[test]
    fn later_declaration_in_the_same_rule_wins() {
        let css = "div { color: red; color: green; }";
        let html = r#"<div id="x"></div>"#;
        assert_eq!(style(html, css, "x").color, "green");
    }

    #[test]
    fn inheritance_copies_text_properties_only() {
        let css = "body { color: teal; font-weight: bold; display: block; margin: 8px; }";
        let html = r#"<body id="b"><p id="p">x</p></body>"#;

        let child = style(html, css, "p");
        assert_eq!(child.color, "teal");
        assert_eq!(child.font_weight, 700);
        assert_eq!(child.display, "inline"); // not inherited
        assert_eq!(child.margin, [0.0; 4]); // not inherited

        let parent = style(html, css, "b");
        assert_eq!(parent.display, "block");
        assert_eq!(parent.margin, [8.0; 4]);
    }

    #[test]
    fn child_can_override_an_inherited_value() {
        let css = "body { color: teal; } p { color: maroon; }";
        let html = r#"<body><p id="p">x</p></body>"#;
        assert_eq!(style(html, css, "p").color, "maroon");
    }

    #[test]
    fn descendant_combinator_needs_an_ancestor() {
        let css = "div p { color: red; }";
        let html = r#"<div id="d"><section><p id="in">x</p></section></div><p id="out">y</p>"#;

        assert_eq!(style(html, css, "in").color, "red");
        assert_eq!(style(html, css, "out").color, "black");
    }

    #[test]
    fn id_class_and_tag_all_have_to_match() {
        let css = "p.note#lead { color: olive; }";
        let html = r#"<p id="lead" class="note big">x</p>"#;
        assert_eq!(style(html, css, "lead").color, "olive");
    }

    #[test]
    fn comma_list_keeps_each_selectors_specificity() {
        // `#x` in the list must count as an id even though `p` comes second.
        let css = "#x, p { color: red; } p { color: green; }";
        let html = r#"<p id="x">x</p>"#;
        assert_eq!(style(html, css, "x").color, "red");
    }

    #[test]
    fn unsupported_combinator_is_dropped_not_misapplied() {
        let css = "div > p { color: red; }";
        let html = r#"<div><p id="p">x</p></div>"#;
        assert_eq!(style(html, css, "p").color, "black");
    }

    #[test]
    fn margin_shorthand_expands() {
        let html = r#"<div id="x"></div>"#;
        assert_eq!(
            style(html, "div { margin: 1px 2px 3px 4px; }", "x").margin,
            [1.0, 2.0, 3.0, 4.0]
        );
        assert_eq!(
            style(html, "div { margin: 5px 6px; }", "x").margin,
            [5.0, 6.0, 5.0, 6.0]
        );
        assert_eq!(style(html, "div { margin: 0; }", "x").margin, [0.0; 4]);
    }

    #[test]
    fn numeric_and_named_values_parse() {
        let html = r#"<div id="x"></div>"#;
        let rendered = style(
            html,
            "div { color: #ff0000; font-weight: 650; display: flex; }",
            "x",
        );
        assert_eq!(rendered.color, "#ff0000");
        assert_eq!(rendered.font_weight, 650);
        assert_eq!(rendered.display, "flex");
    }

    #[test]
    fn invalid_declarations_are_skipped() {
        let css = "div { color: red; margin: nope; display: };";
        let html = r#"<div id="x"></div>"#;
        let result = style(html, css, "x");
        assert_eq!(result.color, "red");
        assert_eq!(result.margin, [0.0; 4]);
        assert_eq!(result.display, "inline");
    }
}

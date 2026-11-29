//! Resolve author styles for layout and painting.
//!
//! Qualified rules, media queries, and inline styles are supported. Layered
//! and other conditional rules still need evaluation for general page capture.

use std::collections::HashMap;

use crate::css_cascade::{cascade_sort, CascadeEntry, ComputedStyle, Origin};
use crate::css_parser::ast::{Block, Rule};
use crate::css_selectors::{
    matches_selector, parse_selector_list, Component, Element as _, Selector, SimpleSelector,
    Specificity,
};
use crate::css_values::property::PropertyDeclaration;
use crate::dom::{node::NodeId, Dom, DomElement};

/// One qualified rule, flattened to a single complex selector.
struct RuleEntry {
    selector: Selector,
    declarations: Vec<PropertyDeclaration>,
    order: u32,
    specificity: Specificity,
}

/// Index key taken from the rule's rightmost compound selector.
///
/// Only rules whose key can possibly match an element are tested against it,
/// which turns the naive `elements × rules` scan into a small per-element
/// candidate set. A selector is filed under exactly one key, so no rule is
/// tested twice.
#[derive(Hash, PartialEq, Eq)]
enum RuleKey {
    Id(String),
    Class(String),
    Tag(String),
    Universal,
}

fn rule_key(selector: &Selector) -> RuleKey {
    let mut class = None;
    let mut tag = None;
    for component in selector.components() {
        match component {
            Component::Combinator(_) => break,
            Component::Simple(simple) => match simple {
                SimpleSelector::Id(id) => return RuleKey::Id(id.clone()),
                SimpleSelector::Class(name) if class.is_none() => class = Some(name.clone()),
                SimpleSelector::Type(name) if tag.is_none() => tag = Some(name.clone()),
                _ => {}
            },
        }
    }
    match (class, tag) {
        (Some(class), _) => RuleKey::Class(class),
        (None, Some(tag)) => RuleKey::Tag(tag),
        (None, None) => RuleKey::Universal,
    }
}

/// Resolve supported author rules and inline declarations for a document.
pub fn resolve_styles(dom: &Dom, stylesheets: &[String]) -> HashMap<NodeId, ComputedStyle> {
    resolve_styles_for_media(
        dom,
        stylesheets,
        &crate::css_cascade::MediaFeatures::default(),
    )
}

/// Resolve rules for the supplied viewport and media preferences.
pub fn resolve_styles_for_media(
    dom: &Dom,
    stylesheets: &[String],
    media: &crate::css_cascade::MediaFeatures,
) -> HashMap<NodeId, ComputedStyle> {
    let mut rules = Vec::new();
    let mut buckets: HashMap<RuleKey, Vec<usize>> = HashMap::new();
    let mut order = 0u32;
    for text in stylesheets {
        let (sheet, _) = crate::css_parser::parse_stylesheet(text);
        collect_rules(&sheet.rules, media, &mut rules, &mut buckets, &mut order);
    }

    let mut styles = HashMap::new();
    let mut stack = vec![(NodeId::DOCUMENT, None)];
    let mut candidates: Vec<usize> = Vec::new();
    while let Some((id, parent)) = stack.pop() {
        let mut inherited = parent;
        if let Some(element) = DomElement::new(dom, id) {
            candidates.clear();
            if let Some(bucket) =
                buckets.get(&RuleKey::Tag(element.local_name().to_ascii_lowercase()))
            {
                candidates.extend_from_slice(bucket);
            }
            if let Some(element_id) = element.id() {
                if let Some(bucket) = buckets.get(&RuleKey::Id(element_id.to_string())) {
                    candidates.extend_from_slice(bucket);
                }
            }
            if let Some(class_attr) = element.attribute_value("class") {
                for class in class_attr.split_whitespace() {
                    if let Some(bucket) = buckets.get(&RuleKey::Class(class.to_string())) {
                        candidates.extend_from_slice(bucket);
                    }
                }
            }
            if let Some(bucket) = buckets.get(&RuleKey::Universal) {
                candidates.extend_from_slice(bucket);
            }
            candidates.sort_unstable();
            candidates.dedup();

            let mut entries = Vec::new();
            for &index in &candidates {
                let rule = &rules[index];
                if matches_selector(&element, &rule.selector) {
                    entries.extend(rule.declarations.iter().cloned().map(|declaration| {
                        CascadeEntry {
                            declaration,
                            origin: Origin::Author,
                            layer: None,
                            specificity: rule.specificity,
                            source_order: rule.order,
                        }
                    }));
                }
            }
            if let Some(style) =
                dom.get(id)
                    .and_then(|node| node.as_element())
                    .and_then(|element| {
                        element
                            .attrs
                            .iter()
                            .find(|attr| attr.name.local.eq_ignore_ascii_case("style"))
                    })
            {
                let (declarations, _) = crate::css_parser::parse_declaration_list(&style.value);
                for declaration in declarations {
                    if let Ok(parsed) = crate::css_values::parse_property(
                        declaration.name,
                        &declaration.value,
                        declaration.important,
                    ) {
                        entries.extend(parsed.into_iter().map(|declaration| CascadeEntry {
                            declaration,
                            origin: Origin::Author,
                            layer: None,
                            specificity: Specificity::new(u32::MAX, 0, 0),
                            source_order: u32::MAX,
                        }));
                    }
                }
            }
            let computed = ComputedStyle::resolve(
                &cascade_sort(&mut entries),
                parent.and_then(|parent_id| styles.get(&parent_id)),
            );
            styles.insert(id, computed);
            inherited = Some(id);
        }
        for child in dom.children(id).into_iter().rev() {
            stack.push((child, inherited));
        }
    }
    styles
}

fn collect_rules(
    input: &[Rule<'_>],
    media: &crate::css_cascade::MediaFeatures,
    rules: &mut Vec<RuleEntry>,
    buckets: &mut HashMap<RuleKey, Vec<usize>>,
    order: &mut u32,
) {
    for rule in input {
        match rule {
            Rule::At(rule) if rule.name.eq_ignore_ascii_case("media") => {
                if crate::css_cascade::evaluate_media_query(&rule.prelude, media) {
                    if let Some(Block::RuleList(children)) = &rule.block {
                        collect_rules(children, media, rules, buckets, order);
                    }
                }
            }
            Rule::Qualified(rule) => {
                let selector = crate::js_runtime::utils::tokens_to_string(&rule.prelude);
                let Ok(selectors) = parse_selector_list(&selector) else {
                    continue;
                };
                let mut declarations = Vec::new();
                for declaration in &rule.declarations {
                    if let Ok(parsed) = crate::css_values::parse_property(
                        declaration.name,
                        &declaration.value,
                        declaration.important,
                    ) {
                        declarations.extend(parsed);
                    }
                }
                if declarations.is_empty() {
                    continue;
                }
                for selector in selectors {
                    let index = rules.len();
                    let key = rule_key(&selector);
                    let specificity = crate::css_selectors::compute_specificity(&selector);
                    buckets.entry(key).or_default().push(index);
                    rules.push(RuleEntry {
                        selector,
                        declarations: declarations.clone(),
                        order: *order,
                        specificity,
                    });
                    *order = order.saturating_add(1);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{LayoutEngine, Viewport};

    #[test]
    fn stylesheets_and_inline_rules_drive_layout() {
        let dom = crate::html_parser::parse_html(
            "<html><body><div id='target' class='box' style='height: 30px'></div></body></html>",
        );
        let target = dom.get_element_by_id("target").unwrap();
        let styles = resolve_styles(&dom, &[
            ".box { width: 80px; height: 10px; border-left-width: 0px; border-right-width: 0px; border-top-width: 0px; border-bottom-width: 0px } #target { width: 200px }".into(),
        ]);
        let mut layout = LayoutEngine::new(Viewport::new(800.0, 600.0));
        layout.compute_with_styles(&dom, &styles);
        assert_eq!(layout.get_offset_width(&dom, target), 200.0);
        assert_eq!(layout.get_offset_height(&dom, target), 30.0);
    }

    #[test]
    fn media_rules_follow_viewport_and_important_priority() {
        let dom = crate::html_parser::parse_html("<div id='target' style='width: 100px'></div>");
        let target = dom.get_element_by_id("target").unwrap();
        let sheets =
            vec!["@media (min-width: 500px) { #target { width: 250px !important } }".into()];
        let mut media = crate::css_cascade::MediaFeatures {
            width: 800.0,
            ..Default::default()
        };
        let styles = resolve_styles_for_media(&dom, &sheets, &media);
        let mut layout = LayoutEngine::new(Viewport::new(800.0, 600.0));
        layout.compute_with_styles(&dom, &styles);
        let wide = layout.get_offset_width(&dom, target);
        media.width = 400.0;
        let styles = resolve_styles_for_media(&dom, &sheets, &media);
        layout.compute_with_styles(&dom, &styles);
        let narrow = layout.get_offset_width(&dom, target);
        assert_eq!(wide - narrow, 150.0);
    }
}

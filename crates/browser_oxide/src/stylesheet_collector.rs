use crate::dom::node::{NodeData, NodeId};
use crate::dom::Dom;
use std::cell::Cell;

thread_local! {
    static DEFER_STYLESHEETS: Cell<bool> = const { Cell::new(false) };
}

/// Restores the calling thread's previous stylesheet-loading mode on drop.
pub struct DeferredStylesheetsGuard {
    previous: bool,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl Drop for DeferredStylesheetsGuard {
    fn drop(&mut self) {
        DEFER_STYLESHEETS.with(|deferred| deferred.set(self.previous));
    }
}

/// Defer automatic stylesheet loading on this thread until a screenshot.
pub fn defer_stylesheets_for_thread() -> DeferredStylesheetsGuard {
    let previous = DEFER_STYLESHEETS.with(|deferred| deferred.replace(true));
    DeferredStylesheetsGuard {
        previous,
        _thread_bound: std::marker::PhantomData,
    }
}

/// Whether automatic stylesheet loading is deferred on the calling thread.
pub fn stylesheets_deferred() -> bool {
    DEFER_STYLESHEETS.with(Cell::get)
}

/// Collect inline styles only when normal stylesheet loading is enabled.
pub fn navigation_inline_styles(dom: &Dom) -> Vec<String> {
    if stylesheets_deferred() {
        Vec::new()
    } else {
        resolve_inline_only(&find_stylesheets(dom))
    }
}

/// Fetch navigation styles unless the current browser has deferred them.
pub async fn navigation_styles(
    dom: &Dom,
    base_url: &str,
    client: &crate::net::HttpClient,
) -> (Vec<String>, Vec<crate::net::TimingStats>) {
    if stylesheets_deferred() {
        return (Vec::new(), Vec::new());
    }
    let entries = find_stylesheets(dom);
    let base = url::Url::parse(base_url).ok();
    let requests = entries.iter().map(|entry| async {
        match entry {
            StylesheetEntry::Inline(css) => Some((css.clone(), None)),
            StylesheetEntry::External(href) => {
                let url = base.as_ref()?.join(href).ok()?;
                let response = client.get_follow(url.as_str(), 10).await.ok()?;
                if !response.ok() {
                    return None;
                }
                let css = response.text();
                if css.trim_start().starts_with("<!") {
                    return None;
                }
                Some((css, Some(response.timings.clone())))
            }
        }
    });
    let mut styles = Vec::new();
    let mut timings = Vec::new();
    for (css, timing) in futures_util::future::join_all(requests)
        .await
        .into_iter()
        .flatten()
    {
        styles.push(css);
        if let Some(timing) = timing {
            timings.push(timing);
        }
    }
    (styles, timings)
}

/// A stylesheet entry — either inline CSS or an external URL to fetch.
#[derive(Debug, Clone)]
pub enum StylesheetEntry {
    /// CSS text from a `<style>` block.
    Inline(String),
    /// href URL from `<link rel="stylesheet" href="...">`.
    External(String),
}

/// Find all stylesheets in the DOM: `<style>` blocks and `<link rel="stylesheet">` tags.
/// Returns entries in document order. Mirrors the `script_runner::find_scripts` pattern.
pub fn find_stylesheets(dom: &Dom) -> Vec<StylesheetEntry> {
    let mut entries = Vec::new();
    let mut visited = std::collections::HashSet::new();
    visited.insert(NodeId::DOCUMENT);
    collect_stylesheets(dom, NodeId::DOCUMENT, &mut entries, &mut visited);
    entries
}

fn collect_stylesheets(
    dom: &Dom,
    node_id: NodeId,
    entries: &mut Vec<StylesheetEntry>,
    visited: &mut std::collections::HashSet<NodeId>,
) {
    let children = dom.children(node_id);
    for child_id in children {
        if !visited.insert(child_id) {
            continue;
        }
        if let Some(node) = dom.get(child_id) {
            if let NodeData::Element(elem) = &node.data {
                // <style> blocks
                if elem.name.local.eq_ignore_ascii_case("style") {
                    let type_attr = elem
                        .attrs
                        .iter()
                        .find(|a| a.name.local == "type")
                        .map(|a| a.value.as_str());
                    match type_attr {
                        None | Some("text/css") | Some("") => {
                            let css = dom.text_content(child_id);
                            if !css.trim().is_empty() {
                                entries.push(StylesheetEntry::Inline(css));
                            }
                        }
                        _ => {}
                    }
                }

                // <link rel="stylesheet" href="...">
                if elem.name.local.eq_ignore_ascii_case("link") {
                    let is_stylesheet = elem.attrs.iter().any(|a| {
                        a.name.local.eq_ignore_ascii_case("rel")
                            && a.value.to_lowercase().contains("stylesheet")
                    });
                    if is_stylesheet {
                        if let Some(href) = elem
                            .attrs
                            .iter()
                            .find(|a| a.name.local.eq_ignore_ascii_case("href"))
                            .map(|a| a.value.clone())
                        {
                            if !href.trim().is_empty() {
                                entries.push(StylesheetEntry::External(href));
                            }
                        }
                    }
                }
            }
            collect_stylesheets(dom, child_id, entries, visited);
        }
    }
}

/// Resolve inline entries into CSS strings, leaving externals as-is.
/// For use in contexts without an HTTP client (from_html, with_profile).
pub fn resolve_inline_only(entries: &[StylesheetEntry]) -> Vec<String> {
    entries
        .iter()
        .filter_map(|e| match e {
            StylesheetEntry::Inline(css) => Some(css.clone()),
            StylesheetEntry::External(_) => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferral_is_scoped_and_restores_previous_mode() {
        let dom = crate::html_parser::parse_html("<style>p { color: red }</style><p>text</p>");
        assert_eq!(navigation_inline_styles(&dom).len(), 1);
        {
            let _guard = defer_stylesheets_for_thread();
            assert!(navigation_inline_styles(&dom).is_empty());
        }
        assert_eq!(navigation_inline_styles(&dom).len(), 1);
    }

    #[test]
    fn finds_inline_style() {
        let dom = crate::html_parser::parse_html(
            "<html><head><style>.a { color: red; }</style></head><body></body></html>",
        );
        let entries = find_stylesheets(&dom);
        assert_eq!(entries.len(), 1);
        assert!(matches!(&entries[0], StylesheetEntry::Inline(css) if css.contains("color: red")));
    }

    #[test]
    fn finds_link_stylesheet() {
        let dom = crate::html_parser::parse_html(
            r#"<html><head><link rel="stylesheet" href="/style.css"></head><body></body></html>"#,
        );
        let entries = find_stylesheets(&dom);
        assert_eq!(entries.len(), 1);
        assert!(matches!(&entries[0], StylesheetEntry::External(href) if href == "/style.css"));
    }

    #[test]
    fn finds_both_in_order() {
        let dom = crate::html_parser::parse_html(
            r#"<html><head>
                <link rel="stylesheet" href="/a.css">
                <style>.b { color: blue; }</style>
                <link rel="stylesheet" href="/c.css">
            </head><body></body></html>"#,
        );
        let entries = find_stylesheets(&dom);
        assert_eq!(entries.len(), 3);
        assert!(matches!(&entries[0], StylesheetEntry::External(h) if h == "/a.css"));
        assert!(matches!(&entries[1], StylesheetEntry::Inline(_)));
        assert!(matches!(&entries[2], StylesheetEntry::External(h) if h == "/c.css"));
    }

    #[test]
    fn ignores_non_stylesheet_links() {
        let dom = crate::html_parser::parse_html(
            r#"<html><head><link rel="icon" href="/favicon.ico"></head><body></body></html>"#,
        );
        let entries = find_stylesheets(&dom);
        assert!(entries.is_empty());
    }

    #[test]
    fn resolve_inline_only_skips_external() {
        let entries = vec![
            StylesheetEntry::External("/a.css".into()),
            StylesheetEntry::Inline(".b { color: blue }".into()),
            StylesheetEntry::External("/c.css".into()),
        ];
        let resolved = resolve_inline_only(&entries);
        assert_eq!(resolved.len(), 1);
        assert!(resolved[0].contains("color: blue"));
    }
}

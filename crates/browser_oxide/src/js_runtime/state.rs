use crate::dom::{node::NodeId, Dom};
use crate::layout::{LayoutEngine, Viewport};
use std::collections::HashMap;
use std::sync::Arc;

// Multi-document model
// ====================
//
// The engine keeps ONE `Dom` arena per isolate and represents a framed
// document as an additional `Document` root inside it (see
// `Dom::create_document`). Node ids are therefore globally unique across every
// document in the isolate, which means:
//
//   * every node op (`op_dom_get_parent`, `op_dom_append_child`, …) keeps its
//     signature and resolves ids in the same arena;
//   * `_nodeCache`, `_scrollState` and the event listener registry in
//     `dom_bootstrap.js` / `event_bootstrap.js` cannot collide between
//     documents;
//   * no realm lookup is needed in ops — and it could not work anyway, since
//     child-realm callbacks re-enter V8 from timers, microtasks and
//     `MessagePort.onmessage` without passing through `op_eval_in_child_realm`.
//
// The only ops that need to be told which document they act on are the ones
// that take NO node id (`op_dom_document_node`, `op_dom_get_element_by_id`,
// `op_dom_create_element`, `op_dom_get_base_url`, …). JS always knows, because
// it holds the `Document` wrapper.

/// Per-document metadata for a `Document` node living in the shared arena.
///
/// The engine keeps ONE `Dom` arena per isolate and represents a framed
/// document as a second `Document` root inside it. That keeps node ids
/// globally unique (so every existing node op, `_nodeCache` and the listener
/// registry keep working untouched) and needs no realm routing in ops: only
/// the handful of ops that take NO node id need to be told which document they
/// act on.
pub struct DocMeta {
    pub base_url: Option<url::Url>,
    pub stylesheets: Vec<String>,
    pub cached_rules: Vec<CachedRule>,
}

impl DocMeta {
    pub fn new(base_url: Option<url::Url>) -> Self {
        Self {
            base_url,
            stylesheets: Vec::new(),
            cached_rules: Vec::new(),
        }
    }
}

/// Shared state stored in deno_core's OpState, accessible by all ops.
pub struct DomState {
    pub dom: Dom,
    pub layout_engine: LayoutEngine,
    pub base_url: Option<url::Url>,
    /// Console output capture
    pub console_output: Vec<ConsoleMessage>,
    /// localStorage / sessionStorage (in-memory)
    pub storage: HashMap<String, HashMap<String, String>>,
    /// CSS from `<style>` blocks, used by getComputedStyle
    pub stylesheets: Vec<String>,
    /// Parsed and simplified CSS rules for fast lookup
    pub cached_rules: Vec<CachedRule>,
    /// Whether cached_rules was built, including for sheets with no rules.
    pub style_rules_initialized: bool,
    pub stealth_profile: Option<crate::stealth::StealthProfile>,
    /// Active Content Security Policy. Built from the response
    /// `Content-Security-Policy` header(s) plus any
    /// `<meta http-equiv="Content-Security-Policy">` tags found in the
    /// parsed HTML. None means no policy applies (e.g. about:blank,
    /// from_html with no header). The policy applies to ALL fetches —
    /// `<script src>`, `op_fetch`, `op_net_fetch_sync`, iframes — until
    /// the next top-level navigation.
    pub csp_policy: Option<Arc<crate::net::csp::PolicySet>>,
    /// Origin used to resolve `'self'` in CSP source matching. Equals
    /// the document's origin (scheme + host + port of the navigated
    /// URL). None for opaque/about:blank documents — those bypass CSP.
    pub csp_origin: Option<url::Url>,
    /// Resource timings for performance.getEntriesByType('resource')
    pub resource_timings: Vec<crate::net::TimingStats>,
    /// Metadata for every `Document` node in the arena, keyed by the document
    /// node's raw id. Always contains an entry for `NodeId::DOCUMENT`.
    pub doc_meta: HashMap<u32, DocMeta>,
}

#[derive(Debug, Clone)]
pub struct CachedRule {
    pub selector_str: String,
    pub selectors: crate::css_selectors::SelectorList,
    pub declarations: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct ConsoleMessage {
    pub level: ConsoleLevel,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleLevel {
    Log,
    Warn,
    Error,
    Info,
    Debug,
}

impl DomState {
    pub fn new(dom: Dom) -> Self {
        let mut storage = HashMap::new();
        storage.insert("local".to_string(), HashMap::new());
        storage.insert("session".to_string(), HashMap::new());
        let mut layout_engine = LayoutEngine::new(Viewport::new(1920.0, 1080.0));
        if crate::stylesheet_collector::stylesheets_deferred() {
            layout_engine.set_inline_styles_enabled(false);
        }
        Self {
            dom,
            layout_engine,
            base_url: None,
            console_output: Vec::new(),
            storage,
            stylesheets: Vec::new(),
            cached_rules: Vec::new(),
            style_rules_initialized: false,
            stealth_profile: None,
            csp_policy: None,
            csp_origin: None,
            resource_timings: Vec::new(),
            doc_meta: HashMap::new(),
        }
    }

    /// Metadata for the document node `doc_raw`, falling back to the main
    /// document when the id is unknown (defensive: keeps pre-existing call
    /// sites working even if they pass a stale id).
    pub fn doc_meta_for(&self, doc_raw: u32) -> Option<&DocMeta> {
        self.doc_meta.get(&doc_raw)
    }

    pub fn doc_meta_for_mut(&mut self, doc_raw: u32) -> Option<&mut DocMeta> {
        self.doc_meta.get_mut(&doc_raw)
    }

    /// Base URL of the document owning `doc_raw`.
    pub fn base_url_of(&self, doc_raw: u32) -> Option<&url::Url> {
        self.doc_meta
            .get(&doc_raw)
            .and_then(|m| m.base_url.as_ref())
            .or(self.base_url.as_ref())
    }

    /// The document node that owns `node`, found by walking up the arena.
    ///
    /// Used by ops that must act on "the document this node belongs to"
    /// without a per-realm lookup.
    pub fn document_of(&self, node: NodeId) -> NodeId {
        let mut cur = node;
        // Bounded: the arena is a tree, so this terminates; the cap only
        // guards against a corrupted parent chain.
        for _ in 0..10_000 {
            match self.dom.get(cur) {
                Some(n) if n.is_document() => return cur,
                Some(n) => match n.parent {
                    Some(p) => cur = p,
                    None => return NodeId::DOCUMENT,
                },
                None => return NodeId::DOCUMENT,
            }
        }
        NodeId::DOCUMENT
    }

    pub fn update_cached_rules(&mut self) {
        use crate::js_runtime::utils::tokens_to_string;
        self.cached_rules.clear();
        self.style_rules_initialized = true;
        for css_text in &self.stylesheets {
            let (stylesheet, _errors) = crate::css_parser::parse_stylesheet(css_text);
            for rule in &stylesheet.rules {
                if let crate::css_parser::ast::Rule::Qualified(qr) = rule {
                    let selector_str = tokens_to_string(&qr.prelude);
                    if selector_str.is_empty() {
                        continue;
                    }
                    let mut declarations = HashMap::new();
                    for d in &qr.declarations {
                        declarations.insert(
                            d.name.to_string(),
                            tokens_to_string(&d.value).trim().to_string(),
                        );
                    }
                    let selectors = crate::css_selectors::parse_selector_list(&selector_str)
                        .unwrap_or_default();
                    self.cached_rules.push(CachedRule {
                        selector_str,
                        selectors,
                        declarations,
                    });
                }
            }
        }
    }

    pub fn with_base_url(mut self, url: url::Url) -> Self {
        self.base_url = Some(url);
        self
    }
}

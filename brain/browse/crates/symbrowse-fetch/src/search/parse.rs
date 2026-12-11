//! Result-page parsers for the keyless sources.
//!
//! Each parser walks the recorded structure of its source instead of matching
//! one brittle selector chain: DuckDuckGo and Mojeek render a result container
//! with a title anchor and a snippet block, and the Wikipedia API answers a
//! JSON document whose snippets carry `<span class="searchmatch">` markup.

use serde_json::Value;
use url::Url;

use super::Hit;
use crate::dom::{self, Node, text_content};

fn class_tokens(node: &Node) -> Vec<&str> {
    dom::attr(node, "class")
        .map(|classes| classes.split_whitespace().collect())
        .unwrap_or_default()
}

fn has_class(node: &Node, wanted: &str) -> bool {
    class_tokens(node).contains(&wanted)
}

fn tag_of(node: &Node) -> &str {
    match node {
        Node::Element { tag, .. } => tag,
        _ => "",
    }
}

fn children_of(node: &Node) -> &[Node] {
    match node {
        Node::Document { children } | Node::Element { children, .. } => children,
        _ => &[],
    }
}

/// Depth-first walk in document order, calling `visit` for every element.
fn walk<'a>(node: &'a Node, visit: &mut dyn FnMut(&'a Node)) {
    if matches!(node, Node::Element { .. }) {
        visit(node);
    }
    for child in children_of(node) {
        walk(child, visit);
    }
}

fn find_all<'a>(node: &'a Node, predicate: &dyn Fn(&Node) -> bool) -> Vec<&'a Node> {
    let mut found = Vec::new();
    walk(node, &mut |candidate| {
        if predicate(candidate) {
            found.push(candidate);
        }
    });
    found
}

fn first<'a>(node: &'a Node, predicate: &dyn Fn(&Node) -> bool) -> Option<&'a Node> {
    find_all(node, predicate).into_iter().next()
}

fn text_of(node: &Node) -> String {
    collapse(&text_content(children_of(node)))
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Resolves a possibly scheme-relative or root-relative href against `base`.
fn absolute(href: &str, base: &str) -> String {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') {
        return String::new();
    }
    let candidate = if let Some(rest) = href.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        href.to_owned()
    };
    if candidate.starts_with("http://") || candidate.starts_with("https://") {
        return candidate;
    }
    Url::parse(base)
        .ok()
        .and_then(|base| base.join(&candidate).ok())
        .map_or_else(String::new, |url| url.to_string())
}

/// DuckDuckGo's HTML endpoint wraps every target in
/// `/l/?uddg=<encoded target>&rut=…`; the real target is the `uddg` parameter.
fn unwrap_duckduckgo(href: &str) -> String {
    let owned;
    let candidate = if let Some(rest) = href.strip_prefix("//") {
        owned = format!("https://{rest}");
        owned.as_str()
    } else {
        href
    };
    let Ok(url) = Url::parse(candidate) else {
        return href.to_owned();
    };
    if !url.path().starts_with("/l/") {
        return url.to_string();
    }
    url.query_pairs()
        .find(|(key, _)| key == "uddg")
        .map_or_else(|| url.to_string(), |(_, value)| value.into_owned())
}

/// DuckDuckGo HTML (`html.duckduckgo.com/html/?q=`).
///
/// One `div.result` per hit with `a.result__a` as the title anchor and an
/// element carrying `result__snippet` as the snippet.
pub(super) fn duckduckgo(body: &str, base: &str) -> Vec<Hit> {
    let Ok(tree) = dom::parse(body.as_bytes()) else {
        return Vec::new();
    };
    let containers = find_all(&tree.root, &|node| {
        tag_of(node) == "div" && has_class(node, "result")
    });
    let mut hits = Vec::new();
    for container in containers {
        let Some(anchor) = first(container, &|node| {
            tag_of(node) == "a" && has_class(node, "result__a")
        }) else {
            continue;
        };
        let Some(href) = dom::attr(anchor, "href") else {
            continue;
        };
        let snippet = first(container, &|node| has_class(node, "result__snippet"))
            .map(text_of)
            .unwrap_or_default();
        hits.push(Hit {
            title: text_of(anchor),
            url: absolute(&unwrap_duckduckgo(href), base),
            snippet,
        });
    }
    hits
}

/// Mojeek (`www.mojeek.com/search?q=`).
///
/// Mojeek renders `<ul class="results-standard">` with one `<li>` per result;
/// the title anchor carries `class="ob"` (older pages used an `<h2>` with
/// `class="title"`), the snippet is the first `<p>` in the item.
pub(super) fn mojeek(body: &str, base: &str) -> Vec<Hit> {
    let Ok(tree) = dom::parse(body.as_bytes()) else {
        return Vec::new();
    };
    let items = find_all(&tree.root, &|node| {
        tag_of(node) == "li" && !find_all(node, &is_mojeek_title_anchor).is_empty()
    });
    let mut hits = Vec::new();
    for item in items {
        let anchors = find_all(item, &is_mojeek_title_anchor);
        let Some(anchor) = anchors.first() else {
            continue;
        };
        let Some(href) = dom::attr(anchor, "href") else {
            continue;
        };
        let snippet = first(item, &|node| tag_of(node) == "p")
            .map(text_of)
            .unwrap_or_default();
        hits.push(Hit {
            title: text_of(anchor),
            url: absolute(href, base),
            snippet,
        });
    }
    hits
}

fn is_mojeek_title_anchor(node: &Node) -> bool {
    tag_of(node) == "a" && (has_class(node, "ob") || has_class(node, "title"))
}

/// Wikipedia search API (`action=query&list=search`).
pub(super) fn wikipedia(body: &str) -> Vec<Hit> {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let Some(results) = value
        .get("query")
        .and_then(|query| query.get("search"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for result in results {
        let Some(title) = result.get("title").and_then(Value::as_str) else {
            continue;
        };
        let slug = title.replace(' ', "_");
        let url = match Url::parse("https://en.wikipedia.org/wiki/")
            .ok()
            .and_then(|base| base.join(&slug).ok())
        {
            Some(url) => url.to_string(),
            None => continue,
        };
        let snippet = result
            .get("snippet")
            .and_then(Value::as_str)
            .map(strip_markup)
            .unwrap_or_default();
        hits.push(Hit {
            title: title.to_owned(),
            url,
            snippet,
        });
    }
    hits
}

/// Removes `<span class="searchmatch">…</span>` markup and decodes the few
/// entities the API emits in snippets.
fn strip_markup(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for character in raw.chars() {
        match character {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(character),
            _ => {}
        }
    }
    let out = out
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&");
    collapse(&out)
}

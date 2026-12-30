use ego_tree::iter::Edge;
use finds_domain::text::trim;
use html5ever::driver::{self, ParseOpts};
use html5ever::tendril::TendrilSink;
use html5ever::tree_builder::TreeBuilderOpts;
use html5ever::{QualName, local_name, ns};
use scraper::node::Element;
use scraper::{ElementRef, Html, HtmlTreeSink, Node, Selector};
use serde_json::Value;

#[rustfmt::skip]
const BLOCK_ELEMENTS: &[&str] = &[
    "html", "head", "body", "frameset", "script", "noscript", "style", "meta", "link", "title", "frame",
    "noframes", "section", "nav", "aside", "hgroup", "header", "footer", "p", "h1", "h2", "h3", "h4", "h5",
    "h6", "ul", "ol", "pre", "div", "blockquote", "hr", "address", "figure", "figcaption", "form", "fieldset",
    "ins", "del", "dl", "dt", "dd", "li", "table", "caption", "thead", "tfoot", "tbody", "colgroup", "col",
    "tr", "th", "td", "video", "audio", "canvas", "details", "menu", "plaintext", "template", "article", "main",
    "svg", "math", "center", "dir", "applet", "marquee", "listing", "button",
];

pub fn parse(document: &str) -> Html {
    driver::parse_document(HtmlTreeSink::new(Html::new_document()), options()).one(document)
}

/// Without scripting, `<noscript>` holds elements instead of raw markup.
fn options() -> ParseOpts {
    let tree_builder = TreeBuilderOpts { scripting_enabled: false, ..TreeBuilderOpts::default() };
    ParseOpts { tree_builder, ..ParseOpts::default() }
}

pub fn select<'a>(document: &'a Html, selector: &'static str) -> Vec<ElementRef<'a>> {
    document.select(&Selector::parse(selector).expect("a valid constant selector")).collect()
}

/// The trimmed JSON a Next.js page embeds for hydration, or an empty string.
pub fn next_data(document: &Html) -> String {
    let script = select(document, "script#__NEXT_DATA__").into_iter().next();
    script.map(|script| trim(&script.text().collect::<String>()).to_owned()).unwrap_or_default()
}

pub fn json_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(_) | Value::Bool(_) => Some(value.to_string()),
        _ => None,
    }
}

pub fn fragment_text(fragment: &str) -> String {
    let body = QualName::new(None, ns!(html), local_name!("body"));
    let sink = HtmlTreeSink::new(Html::new_fragment());
    let parsed = driver::parse_fragment(sink, options(), body, Vec::new(), false).one(fragment);
    text(parsed.root_element())
}

/// The visible text with collapsed whitespace, where block elements and `<br>` separate words.
/// Posting hashes depend on this exact form.
pub fn text(root: ElementRef<'_>) -> String {
    let mut text = String::new();
    for edge in root.traverse() {
        match edge {
            Edge::Open(node) => match node.value() {
                Node::Text(content) => {
                    let ancestors = || node.ancestors().filter_map(|ancestor| ancestor.value().as_element());
                    if ancestors().next().is_some_and(is_raw_data) {
                        continue;
                    }
                    if ancestors().take(6).any(preserves_whitespace) {
                        text.push_str(content);
                    } else {
                        push_collapsed(&mut text, content);
                    }
                }
                Node::Element(element) if is_block(element) || element.name() == "br" => push_space(&mut text),
                _ => {}
            },
            Edge::Close(node) => {
                let followed = node.next_sibling().is_some_and(|next| match next.value() {
                    Node::Text(_) => true,
                    Node::Element(next) => !is_custom_or_namespaced(next),
                    _ => false,
                });
                if followed && node.value().as_element().is_some_and(is_block) {
                    push_space(&mut text);
                }
            }
        }
    }
    trim(&text).to_owned()
}

fn push_space(text: &mut String) {
    if !text.is_empty() && !text.ends_with(' ') {
        text.push(' ');
    }
}

fn push_collapsed(text: &mut String, content: &str) {
    for c in content.chars() {
        match c {
            ' ' | '\t' | '\n' | '\u{c}' | '\r' | '\u{a0}' => push_space(text),
            '\u{200b}' | '\u{ad}' => {}
            _ => text.push(c),
        }
    }
}

fn is_raw_data(element: &Element) -> bool {
    matches!(element.name(), "script" | "style")
}

fn is_custom_or_namespaced(element: &Element) -> bool {
    element.name().contains(['-', ':'])
}

fn preserves_whitespace(element: &Element) -> bool {
    matches!(element.name(), "pre" | "plaintext" | "title" | "textarea")
}

fn is_block(element: &Element) -> bool {
    BLOCK_ELEMENTS.contains(&element.name())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_collapses_whitespace_and_separates_blocks_and_line_breaks() {
        for (html, expected) in [
            ("<h2>What you will do</h2><p>Build systems</p>", "What you will do Build systems"),
            ("<p>Build &amp; operate</p>", "Build & operate"),
            ("  one\n\t two&nbsp;&nbsp;three  ", "one two three"),
            ("<div>One</div>Two<div>Three</div><span>Four</span>", "One Two Three Four"),
            ("a<br>b<br/> c", "a b c"),
            ("<b>bo</b><i>ld</i> <a>link</a>s", "bold links"),
            ("<ul><li>a<li>b</ul><table><tr><td>c<td>d</table>", "a b c d"),
            ("soft\u{ad}hy\u{200b}phen \u{200b} gap", "softhyphen gap"),
            ("a <pre>\n b\n  c </pre> d", "a  b\n  c d"),
            ("x<script>secret()</script><style>p{}</style>y<!-- z -->", "x y"),
            ("<div>One</div><!-- -->Two", "OneTwo"),
            ("<p>One</p><o:p>Two</o:p><button>Three</button>Four", "OneTwo Three Four"),
            ("<noscript><p>shown</p></noscript>", "shown"),
            ("&lt;b&gt;채용&lt;/b&gt;", "<b>채용</b>"),
            ("<br>&nbsp;", ""),
            ("plain", "plain"),
            ("", ""),
        ] {
            assert_eq!(fragment_text(html), expected, "{html}");
        }
    }

    #[test]
    fn hydration_data_is_the_first_matching_script() {
        let html = r#"<!doctype html><script>0</script><script id="__NEXT_DATA__"> {"a":"<b>"} </script>
            <script id="__NEXT_DATA__">{}</script>"#;
        assert_eq!(next_data(&parse(html)), r#"{"a":"<b>"}"#);
        assert_eq!(next_data(&parse("<div id='__NEXT_DATA__'>{}</div>")), "");
    }
}

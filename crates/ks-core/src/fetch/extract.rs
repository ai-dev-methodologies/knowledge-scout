//! HTML → main content → Markdown, plus the front matter of a collected article.
use scraper::{ElementRef, Html, Node, Selector};
use std::collections::HashMap;
use url::Url;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extracted {
    pub title: Option<String>,
    pub author: Option<String>,
    pub published_at: Option<String>,
    pub canonical: Option<String>,
    pub markdown: String,
}

const SKIP: &[&str] = &["script", "style", "noscript", "svg", "iframe", "nav", "footer", "aside", "form", "button", "template", "head", "select", "dialog"];
const BLOCK: &[&str] = &[
    "address",
    "article",
    "blockquote",
    "body",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "tbody",
    "thead",
    "tr",
    "ul",
];

fn collapse(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut space = false;
    for c in t.chars() {
        if c.is_whitespace() {
            space = true;
        } else {
            if space {
                out.push(' ');
            }
            space = false;
            out.push(c);
        }
    }
    if space {
        out.push(' ');
    }
    out
}

/// The text a reader sees: text nodes under `el`, without those inside script, style, noscript and the other skipped
/// elements.
fn visible_text(el: ElementRef) -> String {
    fn walk(el: ElementRef, out: &mut String) {
        for child in el.children() {
            match child.value() {
                Node::Text(t) => out.push_str(t),
                Node::Element(e) if !SKIP.contains(&e.name()) => walk(ElementRef::wrap(child).expect("an element node"), out),
                _ => {}
            }
        }
    }
    let mut out = String::new();
    walk(el, &mut out);
    out
}

fn text_of(el: ElementRef) -> String {
    collapse(&visible_text(el)).trim().to_string()
}

fn skipped(el: ElementRef) -> bool {
    SKIP.contains(&el.value().name()) || el.ancestors().filter_map(ElementRef::wrap).any(|a| SKIP.contains(&a.value().name()))
}

struct Ctx<'a> {
    base: &'a Url,
}

fn inline(el: ElementRef, cx: &Ctx) -> String {
    let mut out = String::new();
    for c in el.children() {
        match c.value() {
            Node::Text(t) => out.push_str(&collapse(t)),
            Node::Element(e) => {
                let ce = ElementRef::wrap(c).expect("element node");
                let name = e.name();
                if SKIP.contains(&name) {
                    continue;
                }
                let inner = inline(ce, cx);
                let t = inner.trim();
                out.push_str(&match name {
                    "br" => "\n".to_string(),
                    _ if t.is_empty() => inner,
                    "a" => match e.attr("href").and_then(|h| cx.base.join(h).ok()).filter(|u| matches!(u.scheme(), "http" | "https")) {
                        Some(u) => format!("[{t}]({u})"),
                        None => inner,
                    },
                    "strong" | "b" => format!("**{t}**"),
                    "em" | "i" => format!("*{t}*"),
                    "code" => format!("`{t}`"),
                    _ => inner,
                });
            }
            _ => {}
        }
    }
    out
}

fn flush(buf: &mut String, blocks: &mut Vec<String>) {
    let text: Vec<&str> = buf.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect();
    if !text.is_empty() {
        blocks.push(text.join("\n"));
    }
    buf.clear();
}

fn blocks_of(el: ElementRef, cx: &Ctx, blocks: &mut Vec<String>) {
    let mut buf = String::new();
    for c in el.children() {
        match c.value() {
            Node::Text(t) => buf.push_str(&collapse(t)),
            Node::Element(e) => {
                let ce = ElementRef::wrap(c).expect("element node");
                let name = e.name();
                if SKIP.contains(&name) {
                    continue;
                }
                if !BLOCK.contains(&name) {
                    buf.push_str(&inline(ce, cx));
                    continue;
                }
                flush(&mut buf, blocks);
                block(ce, name, cx, blocks);
            }
            _ => {}
        }
    }
    flush(&mut buf, blocks);
}

fn block(el: ElementRef, name: &str, cx: &Ctx, blocks: &mut Vec<String>) {
    match name {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let t = inline(el, cx);
            let t = t.trim();
            if !t.is_empty() {
                blocks.push(format!("{} {t}", "#".repeat(name[1..].parse().unwrap_or(1))));
            }
        }
        "p" | "dt" | "dd" | "figcaption" | "summary" | "address" => {
            let mut buf = inline(el, cx);
            flush(&mut buf, blocks);
        }
        "ul" | "ol" => {
            let mut lines = vec![];
            let mut n = 0;
            for li in el.children().filter_map(ElementRef::wrap).filter(|c| c.value().name() == "li") {
                let mut inner = vec![];
                blocks_of(li, cx, &mut inner);
                if inner.is_empty() {
                    continue;
                }
                n += 1;
                let mark = if name == "ol" { format!("{n}. ") } else { "- ".to_string() };
                let body = inner.join("\n");
                let mut it = body.lines();
                lines.push(format!("{mark}{}", it.next().unwrap_or("")));
                lines.extend(it.map(|l| format!("  {l}")));
            }
            if !lines.is_empty() {
                blocks.push(lines.join("\n"));
            }
        }
        "pre" => {
            let t = visible_text(el);
            if !t.trim().is_empty() {
                blocks.push(format!("```\n{}\n```", t.trim_matches('\n').trim_end()));
            }
        }
        "blockquote" => {
            let mut inner = vec![];
            blocks_of(el, cx, &mut inner);
            if !inner.is_empty() {
                blocks.push(inner.join("\n\n").lines().map(|l| if l.is_empty() { ">".to_string() } else { format!("> {l}") }).collect::<Vec<_>>().join("\n"));
            }
        }
        "hr" => blocks.push("---".into()),
        "tr" => {
            let cells: Vec<String> = el.children().filter_map(ElementRef::wrap).filter(|c| matches!(c.value().name(), "td" | "th")).map(|c| text_of(c)).collect();
            if cells.iter().any(|c| !c.is_empty()) {
                blocks.push(cells.join(" | "));
            }
        }
        _ => blocks_of(el, cx, blocks),
    }
}

fn sel(s: &str) -> Selector {
    Selector::parse(s).expect("static selector")
}

fn longest<'a>(doc: &'a Html, css: &str) -> Option<ElementRef<'a>> {
    doc.select(&sel(css)).filter(|e| !skipped(*e)).max_by_key(|e| text_of(*e).chars().count()).filter(|e| text_of(*e).chars().count() >= MIN_ROOT)
}

/// Shorter than this, an `<article>` or `<main>` is not trusted as the page's content.
const MIN_ROOT: usize = 140;

/// Readability-style: each paragraph scores its text length for its parent and half for its grandparent.
fn densest(doc: &Html) -> Option<ElementRef<'_>> {
    let mut score = HashMap::new();
    for p in doc.select(&sel("p, pre")) {
        let len = text_of(p).chars().count();
        if len < 25 || skipped(p) {
            continue;
        }
        let mut up = p.ancestors().filter_map(ElementRef::wrap);
        if let Some(parent) = up.next() {
            score.entry(parent.id()).or_insert((0.0, parent)).0 += len as f64;
        }
        if let Some(grand) = up.next() {
            score.entry(grand.id()).or_insert((0.0, grand)).0 += len as f64 / 2.0;
        }
    }
    score.into_values().max_by(|a, b| a.0.total_cmp(&b.0).then(b.1.id().cmp(&a.1.id()))).map(|(_, el)| el)
}

fn meta_content(doc: &Html, keys: &[(&str, &str)]) -> Option<String> {
    for (attr, val) in keys {
        let found = doc.select(&sel(&format!("meta[{attr}=\"{val}\"]"))).filter_map(|m| m.value().attr("content")).map(|c| collapse(c).trim().to_string()).find(|c| !c.is_empty());
        if found.is_some() {
            return found;
        }
    }
    None
}

pub fn extract(html: &str, base: &Url) -> Extracted {
    let doc = Html::parse_document(html);
    let cx = Ctx { base };
    let title = meta_content(&doc, &[("property", "og:title"), ("name", "twitter:title")])
        .or_else(|| doc.select(&sel("title")).next().map(text_of).filter(|t| !t.is_empty()))
        .or_else(|| doc.select(&sel("h1")).next().map(text_of).filter(|t| !t.is_empty()));
    let author = meta_content(&doc, &[("name", "author"), ("property", "article:author"), ("name", "article:author")]);
    let published_at = meta_content(&doc, &[("property", "article:published_time"), ("name", "date"), ("name", "pubdate"), ("itemprop", "datePublished")])
        .or_else(|| doc.select(&sel("time[datetime]")).next().and_then(|t| t.value().attr("datetime")).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
    let canonical = doc
        .select(&sel("link[rel=canonical]"))
        .next()
        .and_then(|l| l.value().attr("href"))
        .and_then(|h| base.join(h.trim()).ok())
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(|u| u.to_string());
    let root = longest(&doc, "article").or_else(|| longest(&doc, "main")).or_else(|| densest(&doc)).or_else(|| doc.select(&sel("body")).next());
    let mut blocks = vec![];
    if let Some(el) = root {
        // the root itself may be a heading-less container: render it as a block of its own name
        block(el, el.value().name(), &cx, &mut blocks);
    }
    Extracted { title, author, published_at, canonical, markdown: blocks.join("\n\n") }
}

pub struct Meta<'a> {
    pub url: &'a str,
    pub fetched_at: &'a str,
    pub sha256: &'a str,
    pub fetcher: &'a str,
}

pub fn front_matter(x: &Extracted, m: &Meta) -> String {
    // JSON strings are valid YAML scalars, so any title survives quoting
    let q = |s: &str| serde_json::to_string(s).expect("string serializes");
    let opt = |v: &Option<String>| v.as_deref().map_or("null".to_string(), q);
    format!(
        "---\nurl: {}\ncanonical: {}\ntitle: {}\nauthor: {}\npublished_at: {}\nfetched_at: {}\nsha256: {}\nfetcher: {}\n---\n",
        q(m.url),
        opt(&x.canonical),
        opt(&x.title),
        opt(&x.author),
        opt(&x.published_at),
        q(m.fetched_at),
        q(m.sha256),
        q(m.fetcher)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://blog.example.com/posts/a?utm=1").unwrap()
    }
    const PARA: &str = "Agent memory systems store what an agent learned so that later runs can reuse it without repeating the work.";

    #[test]
    fn article_is_preferred_and_page_chrome_is_dropped() {
        let html = format!(
            r#"<html><head><title>Site | Memory notes</title></head><body>
            <nav><a href="/">Home</a><a href="/about">About</a></nav>
            <div class="sidebar"><p>Subscribe to our newsletter today and get nothing but marketing.</p></div>
            <article><h1>Memory notes</h1><p>{PARA}</p><p>Second paragraph with <a href="/ref/1">a link</a>, <strong>bold</strong> and <em>italic</em> and <code>code()</code>.</p></article>
            <footer>Copyright nobody</footer><script>var tracking = 1;</script></body></html>"#
        );
        let x = extract(&html, &base());
        assert!(x.markdown.contains("# Memory notes"), "{}", x.markdown);
        assert!(x.markdown.contains(PARA));
        assert!(x.markdown.contains("[a link](https://blog.example.com/ref/1)"), "{}", x.markdown);
        assert!(x.markdown.contains("**bold**") && x.markdown.contains("*italic*") && x.markdown.contains("`code()`"));
        for dropped in ["Subscribe", "Home", "Copyright", "tracking"] {
            assert!(!x.markdown.contains(dropped), "{dropped} leaked: {}", x.markdown);
        }
    }

    #[test]
    fn script_style_and_noscript_text_never_leaks_through_cells_or_pre() {
        let html = format!(
            r#"<body><article><p>{PARA}</p><table><tr><td><style>.leak{{color:red}}</style>cell one</td><th><script>var SECRET = 1;</script>head</th></tr></table>
            <pre><script>var PRESECRET = 2;</script>let x = 1;</pre><p>Shown <noscript>NOSCRIPT text</noscript>here.</p></article></body>"#
        );
        let x = extract(&html, &base());
        for leaked in [".leak", "SECRET", "PRESECRET", "NOSCRIPT"] {
            assert!(!x.markdown.contains(leaked), "{leaked} leaked: {}", x.markdown);
        }
        assert!(x.markdown.contains("cell one | head") && x.markdown.contains("let x = 1;"), "{}", x.markdown);
    }

    #[test]
    fn script_text_does_not_make_an_article_the_longest() {
        let json = "x".repeat(5000);
        let html = format!(
            r#"<body><article><script type="application/ld+json">{{"a":"{json}"}}</script><p>Tiny teaser.</p></article><article><h1>Real</h1><p>{PARA}</p><p>{PARA} Two.</p></article></body>"#
        );
        let x = extract(&html, &base());
        assert!(x.markdown.contains("# Real"), "{}", x.markdown);
    }

    #[test]
    fn main_is_used_without_an_article() {
        let html = format!("<body><div><p>{PARA}</p></div><main><h2>Inside main</h2><p>{PARA} Again.</p></main></body>");
        let x = extract(&html, &base());
        assert!(x.markdown.contains("## Inside main"));
        assert!(!x.markdown.starts_with(PARA), "the div outside main is not content: {}", x.markdown);
    }

    #[test]
    fn text_density_finds_the_content_div_when_there_is_no_article_or_main() {
        let long = |n: u32| format!("<p>Paragraph {n}: {PARA} {PARA}</p>");
        let html = format!(
            r#"<body><div id="menu"><ul><li><a href="/a">One</a></li><li><a href="/b">Two</a></li></ul></div>
            <div id="content">{}{}{}</div><div id="ad"><p>Buy now</p></div></body>"#,
            long(1),
            long(2),
            long(3)
        );
        let x = extract(&html, &base());
        assert!(x.markdown.contains("Paragraph 1") && x.markdown.contains("Paragraph 3"), "{}", x.markdown);
        assert!(!x.markdown.contains("Buy now") && !x.markdown.contains("One"), "{}", x.markdown);
    }

    #[test]
    fn lists_code_blocks_and_quotes_become_markdown() {
        let html = "<article><ul><li>first</li><li>second</li></ul><ol><li>a</li></ol><pre><code>let x = 1;\nlet y = 2;</code></pre><blockquote><p>quoted</p></blockquote></article>";
        let x = extract(html, &base());
        assert!(x.markdown.contains("- first\n- second"), "{}", x.markdown);
        assert!(x.markdown.contains("```\nlet x = 1;\nlet y = 2;\n```"), "{}", x.markdown);
        assert!(x.markdown.contains("> quoted"), "{}", x.markdown);
    }

    #[test]
    fn metadata_comes_from_meta_tags_the_canonical_link_and_title() {
        let html = r#"<head><title>Plain title</title><meta property="og:title" content="OG title">
            <meta name="author" content="Ada Lovelace"><meta property="article:published_time" content="2026-11-30T09:00:00Z">
            <link rel="canonical" href="/posts/a"></head><body><article><p>x</p></article></body>"#;
        let x = extract(html, &base());
        assert_eq!(x.title.as_deref(), Some("OG title"));
        assert_eq!(x.author.as_deref(), Some("Ada Lovelace"));
        assert_eq!(x.published_at.as_deref(), Some("2026-11-30T09:00:00Z"));
        assert_eq!(x.canonical.as_deref(), Some("https://blog.example.com/posts/a"));
        let only_title = extract("<title> Just  a\n title </title><body><p>x</p></body>", &base());
        assert_eq!(only_title.title.as_deref(), Some("Just a title"));
    }

    #[test]
    fn front_matter_has_the_contract_fields_as_valid_yaml() {
        let x = Extracted { title: Some("A \"quoted\": title".into()), author: None, published_at: Some("2026-11-30".into()), canonical: Some("https://e.com/a".into()), markdown: "body".into() };
        let fm = front_matter(&x, &Meta { url: "https://e.com/a?x=1", fetched_at: "2026-12-07T00:00:00Z", sha256: "ab", fetcher: "http" });
        assert!(fm.starts_with("---\n") && fm.ends_with("---\n"));
        let v: serde_yaml::Value = serde_yaml::from_str(fm.strip_prefix("---\n").unwrap().strip_suffix("---\n").unwrap()).unwrap();
        for (k, want) in [
            ("url", "https://e.com/a?x=1"),
            ("canonical", "https://e.com/a"),
            ("title", "A \"quoted\": title"),
            ("published_at", "2026-11-30"),
            ("fetched_at", "2026-12-07T00:00:00Z"),
            ("sha256", "ab"),
            ("fetcher", "http"),
        ] {
            assert_eq!(v[k].as_str(), Some(want), "{k}");
        }
        assert!(v["author"].is_null());
    }
}

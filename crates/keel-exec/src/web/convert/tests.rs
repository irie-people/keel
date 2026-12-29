//! Ordinary pages, and pages written to make a converter slow or large. There
//! is no clock here: a pass that was quadratic would hang the suite.

use super::*;

fn page(text: &str, xml: bool) -> Html {
    Html {
        text: text.to_string(),
        xml,
        capped: AtomicBool::new(false),
        dropped: std::sync::atomic::AtomicUsize::new(0),
    }
}

fn convert(html: &str) -> String {
    markdown(&page(html, false), &AtomicBool::new(false)).expect("not stopped")
}

#[test]
fn headings_blocks_and_breaks() {
    let html = "<h1>Title</h1><p>one\n   two<br>three</p><div>four</div><h3>Sub</h3><hr>five";
    assert_eq!(
        convert(html),
        "# Title\n\none two\nthree\n\nfour\n\n### Sub\n\n---\n\nfive"
    );
}

#[test]
fn inline_marks_links_images_and_entities() {
    let html = "<p>An <em>old</em> <b><strong>bold</strong></b> <code>a&lt;b</code> \
                <a href=\"/x y\">link</a><a href=\"javascript:run()\"> text</a>\
                <a href=\"/empty\"></a> &amp; <img src=i.png alt=\"a cat\"> caf&eacute;</p>";
    assert_eq!(
        convert(html),
        "An *old* **bold** `a<b` [link](/x%20y) text & a cat café"
    );
}

#[test]
fn a_link_around_blocks_still_reads() {
    assert_eq!(
        convert("<a href=/post><div>Title</div><p>More</p></a>"),
        "[Title](/post)\n\nMore"
    );
}

#[test]
fn nested_lists_indent_and_number() {
    let html = "<ul><li>a<ul><li>b</li><li>c</li></ul></li><li><p>d</p></li></ul>\
                <ol><li>first<li>second</ol>after";
    assert_eq!(
        convert(html),
        "* a\n  * b\n  * c\n* d\n\n1. first\n2. second\n\nafter"
    );
}

#[test]
fn quotes_and_preformatted_text() {
    let html = "<blockquote><p>said</p><blockquote>before</blockquote></blockquote>\
                <pre>\nfn a() {\n    <span>b</span>();\n}\n</pre>end";
    assert_eq!(
        convert(html),
        "> said\n>\n> > before\n\n```\nfn a() {\n    b();\n}\n```\n\nend"
    );
}

#[test]
fn a_table_is_a_line_a_row_without_padding() {
    let html = "<table><tr><th>name</th><th>size</th></tr>\
                <tr><td><p>a very long name</p></td><td>1</td></tr></table>";
    assert_eq!(convert(html), "name | size\na very long name | 1");
}

#[test]
fn head_scripts_styles_and_drawings_give_nothing() {
    let html = "<html><head><title>t</title><style>p{}</style></head><body>\
                <script>'<p>no</p>'</script><noscript>no</noscript><template>no</template>\
                <svg><path d=M0 /><title>no</title></svg><svg/><iframe><p>no</p></iframe>yes";
    assert_eq!(convert(html), "yes");
    // Neither `</head>` nor `</svg>` has to be there for the page to show.
    assert_eq!(convert("<head><title>t</title><body>yes"), "yes");
    assert_eq!(convert("<head><meta charset=utf-8><p>yes"), "yes");
    assert_eq!(convert("<svg><path><div>yes</div>"), "yes");
    assert_eq!(convert("<textarea><b></textarea>"), "<b>");
}

#[test]
fn a_small_table_or_deep_quotes_do_not_become_a_huge_text() {
    let table = format!(
        "<table><tr><th>{}</th></tr>{}</table>",
        "w".repeat(20_000),
        "<tr><td>x".repeat(2_000)
    );
    let quotes = format!("{}{}", "<blockquote>".repeat(240), "a<br>".repeat(3_000));
    let lists = format!("{}{}", "<ul><li>".repeat(2_000), "a<br>".repeat(3_000));
    let marks = "<b><i><a href=/x>".repeat(3_000);
    for html in [table, quotes, lists, marks] {
        let text = convert(&html);
        assert!(
            text.len() <= 4 * html.len() + 1024,
            "{} bytes became {}",
            html.len(),
            text.len()
        );
    }
}

#[test]
fn pages_that_nest_without_end_convert_in_one_pass() {
    let pages = [
        "<div><object></div></object>".repeat(40_000),
        format!("<svg>{}", "<td>".repeat(300_000)),
        format!(
            "<svg><foreignObject><div></svg></div></foreignObject><title>{}",
            "<div>".repeat(300_000)
        ),
        "<div>".repeat(1_000_000),
        "<blockquote><ul><li>x".repeat(100_000),
    ];
    for html in pages {
        let text = convert(&html);
        assert!(text.len() <= MAX_TEXT, "{}", text.len());
    }
}

#[test]
fn the_text_is_capped_while_it_is_written_and_says_so() {
    let html = page(&"word ".repeat(600_000), false);
    let text = markdown(&html, &AtomicBool::new(false)).expect("not stopped");
    assert!(text.len() <= MAX_TEXT && html.capped.load(Ordering::Relaxed));
}

#[test]
fn a_set_stop_flag_ends_the_conversion() {
    let attributes: String = (0..200_000).map(|i| format!(" a{i}")).collect();
    let html = format!("<div{attributes}>text");
    assert_eq!(markdown(&page(&html, false), &AtomicBool::new(true)), None);
}

#[test]
fn xhtml_closes_any_element_with_a_slash() {
    let html = "<head/><title/><script src=a.js /><style/><textarea/><p/><b/>one <a href='/x'/>two";
    let text = markdown(&page(html, true), &AtomicBool::new(false)).expect("not stopped");
    assert_eq!(text, "one two");
    // In HTML the slash means nothing, and the script swallows the rest.
    assert_eq!(convert("<script src=a.js />words"), "");
}

#[test]
fn hidden_characters_are_left_out_and_other_letters_kept() {
    let odd = "a\u{61c}\u{200b}\u{202e}\u{2066}\u{feff}\u{e0041}b";
    let html = format!("<p>caf\u{e9} {odd} <a href='/{odd}'>x</a></p><pre>{odd}</pre>");
    assert_eq!(convert(&html), "caf\u{e9} ab [x](/ab)\n\n```\nab\n```");
}

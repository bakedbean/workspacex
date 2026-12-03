//! Normalises a transcript's opening user prompt for display.

/// Removes Claude Code's `<pasted_content id="…">` wrapper tags (added when a
/// prompt arrives as a bracketed paste), keeping the pasted text itself.
/// Unclosed blocks and closing tags without the id are tolerated.
pub fn strip_pasted_content(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let candidate = &rest[lt..];
        match wrapper_tag_len(candidate) {
            Some(len) => {
                // The wrapper puts the tag on its own line; take that newline too.
                let after = &candidate[len..];
                rest = after.strip_prefix('\n').unwrap_or(after);
            }
            None => {
                out.push('<');
                rest = &candidate[1..];
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Byte length of a `<pasted_content …>` or `</pasted_content …>` tag at the
/// start of `s`, or `None` when `s` doesn't start with one.
fn wrapper_tag_len(s: &str) -> Option<usize> {
    const NAME: &str = "pasted_content";
    let body = s.strip_prefix('<')?;
    let body = body.strip_prefix('/').unwrap_or(body);
    let attrs = body.strip_prefix(NAME)?;
    if !(attrs.starts_with('>') || attrs.starts_with(' ')) {
        return None;
    }
    let close = attrs.find(['>', '<', '\n'])?;
    (attrs.as_bytes()[close] == b'>').then(|| s.len() - attrs.len() + close + 1)
}

#[cfg(test)]
mod tests {
    use super::strip_pasted_content;

    // Shape copied from a real Claude Code transcript: leading blank lines,
    // and the closing tag repeats the id.
    const WRAPPED: &str = "\n\n<pasted_content id=\"6022\">\n[message #1102 from workspacex/website-refresh claude; reply with: wsx agent reply 1102 <message>]\nTask: stop wsx from showing the wrapper.\n\nFirst step: grep src/.\n</pasted_content id=\"6022\">\n";

    #[test]
    fn unwraps_a_real_pasted_prompt() {
        assert_eq!(
            strip_pasted_content(WRAPPED),
            "[message #1102 from workspacex/website-refresh claude; reply with: wsx agent reply 1102 <message>]\nTask: stop wsx from showing the wrapper.\n\nFirst step: grep src/."
        );
    }

    #[test]
    fn keeps_text_around_the_block() {
        let text = "here's the output:\n\n\n<pasted_content id=\"0c6b\">\nline one\nline two\n</pasted_content id=\"0c6b\">\nwhat broke?";
        assert_eq!(
            strip_pasted_content(text),
            "here's the output:\n\n\nline one\nline two\nwhat broke?"
        );
    }

    #[test]
    fn unwraps_multiple_blocks() {
        let text = "<pasted_content id=\"a1\">\nfirst\n</pasted_content id=\"a1\">\nand\n<pasted_content id=\"b2\">\nsecond\n</pasted_content id=\"b2\">";
        assert_eq!(strip_pasted_content(text), "first\nand\nsecond");
    }

    #[test]
    fn drops_an_unclosed_tag_but_keeps_its_text() {
        let text = "<pasted_content id=\"f012\">\ntruncated brief";
        assert_eq!(strip_pasted_content(text), "truncated brief");
    }

    #[test]
    fn handles_bare_and_idless_closing_tags() {
        let text = "<pasted_content>\nbody\n</pasted_content>";
        assert_eq!(strip_pasted_content(text), "body");
    }

    #[test]
    fn leaves_plain_prompts_and_lookalike_tags_alone() {
        assert_eq!(strip_pasted_content("fix the bug"), "fix the bug");
        // Not our tag: a different name sharing the prefix, and an escaped one.
        let text = "see <pasted_contents> and <\\pasted_content id=\"x\"> here";
        assert_eq!(strip_pasted_content(text), text);
    }
}

//! What a name, colour or font from the folder may be, and how display text
//! from it is made safe to print.

/// A font family the terminal is given; anything longer is not a font list.
const MAX_FONT_FAMILY: usize = 200;

/// Display text from a file anyone may have written, as it may be shown:
/// at most `max` characters, a line break or tab as a space, and no other
/// control character (C0, DEL, C1) or bidi override, so a name printed by
/// the CLI cannot carry a terminal escape sequence.
pub(super) fn truncate(value: &str, max: usize) -> String {
    value
        .chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => None,
            c if c.is_control() => None,
            c => Some(c),
        })
        .take(max)
        .collect()
}

/// A mod, theme or terminal-colour id: lowercase-led, `[a-z0-9_-]`, short.
pub(crate) fn is_slug(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_alphanumeric())
        && value.len() <= 48
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// `mod/widget`: two slugs.
pub(crate) fn is_widget_key(value: &str) -> bool {
    value
        .split_once('/')
        .is_some_and(|(owner, name)| is_slug(owner) && is_slug(name))
}

pub(super) fn is_theme_name(value: &str) -> bool {
    is_slug(value)
}

pub(super) fn is_hex_colour(value: &str) -> bool {
    value.len() == 7 && value.starts_with('#') && value[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// A CSS custom property name: `--` and a slug.
pub(super) fn is_token_name(value: &str) -> bool {
    value.strip_prefix("--").is_some_and(is_slug)
}

/// A colour or length a token may hold. No `;`, braces, quotes, backslashes
/// or `url(`, so a value cannot close the declaration it is set in or fetch
/// anything.
pub(super) fn is_css_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 120
        && !value.to_ascii_lowercase().contains("url(")
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " #%.,()-/+".contains(c))
}

pub(super) fn is_font_family(value: &str) -> bool {
    value.len() <= MAX_FONT_FAMILY
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || " ,-_\"'".contains(c))
}

#[cfg(test)]
mod tests {
    use crate::remote::web::settings::WebSettings;
    use crate::remote::web::test_support::{dir, write};

    #[test]
    fn names_from_a_repo_carry_no_control_characters() {
        // Printed by `alc remote web layout list` and `list`: an escape
        // sequence there could write the clipboard or rewrite lines.
        let (_temp, web) = dir();
        web.save_layout(
            "evil",
            br#"{"name":"\u001b]52;c;aGk=\u0007Evil\u009b2J","description":"a\nb\u202ec",
                "author":"\u001b[31mme","version":"1\u0008.0"}"#,
        )
        .unwrap();
        let def = &web.layouts()[0].def;
        assert_eq!(def.name, "]52;c;aGk=Evil2J");
        assert_eq!(def.description, "a bc");
        assert_eq!(def.author.as_deref(), Some("[31mme"));
        assert_eq!(def.version.as_deref(), Some("1.0"));
        write(
            &web,
            "mods/m/mod.json",
            r#"{"name":"\u001b[2KMod","description":"\u0007d"}"#,
        );
        write(&web, "mods/m/mod.css", "body{}");
        write(&web, "mods/m/SOURCE", "\u{1b}]0;x\u{7}owner/repo\n");
        let info = &web.mods(&WebSettings::default())[0];
        assert_eq!(
            (info.name.as_str(), info.description.as_str()),
            ("[2KMod", "d")
        );
        assert_eq!(info.source.as_deref(), Some("]0;xowner/repo"));
        write(
            &web,
            "themes/t.json",
            r#"{"name":"\u001b[1mT","mode":"dark","tokens":{}}"#,
        );
        assert_eq!(web.themes()[0].name, "[1mT");
    }
}

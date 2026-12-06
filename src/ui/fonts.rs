//! Font fallback preferences for the desktop UI.

use slint::fontique_012::fontique;

/// Puts the platform's default emoji family in front of the two generic UI
/// fallback chains. Slint always appends `SystemUi` and `SansSerif` after the
/// requested font family; fontconfig resolves those chains through Adwaita
/// Mono, whose monochrome U+1F642 is reached before Noto Color Emoji. The
/// requested "Adwaita Sans" still wins for ordinary text, while emoji now reach
/// the color font first. Only the first emoji family moves, so other script
/// fallbacks keep their order. Explicit monospace text keeps Adwaita Mono.
/// Called by the desktop entry point; the software testing backend does not
/// take this path and cannot verify color glyphs.
pub(crate) fn prefer_color_emoji() {
    let mut collection = slint::fontique_012::shared_collection();
    let Some(emoji) = collection
        .generic_families(fontique::GenericFamily::Emoji)
        .next()
    else {
        return;
    };
    for generic in [
        fontique::GenericFamily::SystemUi,
        fontique::GenericFamily::SansSerif,
    ] {
        let existing = collection.generic_families(generic).collect::<Vec<_>>();
        if existing.first() == Some(&emoji) {
            continue;
        }
        let mut families = Vec::with_capacity(existing.len() + 1);
        families.push(emoji);
        families.extend(existing.into_iter().filter(|family| *family != emoji));
        collection.set_generic_families(generic, families.into_iter());
    }
}

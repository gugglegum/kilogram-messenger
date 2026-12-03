//! Portable, embedded glyph fallbacks. No message transformation or runtime IO.
use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use std::sync::{Arc, OnceLock};

const CJK: &str = "NotoSansCJKsc-Regular";
const EMOJI: &str = "NotoEmoji-Full";
const CJK_BYTES: &[u8] = include_bytes!("../assets/fonts/NotoSansCJKsc-Regular.otf");
const EMOJI_BYTES: &[u8] = include_bytes!("../assets/fonts/NotoEmoji.ttf");

fn definitions() -> &'static FontDefinitions {
    static FONTS: OnceLock<FontDefinitions> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut fonts = FontDefinitions::default();
        fonts
            .font_data
            .insert(CJK.into(), Arc::new(FontData::from_static(CJK_BYTES)));
        fonts
            .font_data
            .insert(EMOJI.into(), Arc::new(FontData::from_static(EMOJI_BYTES)));
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let chain = fonts.families.entry(family).or_default();
            chain.extend([CJK.into(), EMOJI.into()]);
        }
        fonts
    })
}

/// Once at creation of the actual eframe context, shared by both presenters.
/// Cloning definitions shares static font bytes via Arc/Cow; nothing is read
/// or resolved per frame. egui owns the per-context lazy glyph/atlas cache.
pub(crate) fn install(context: &egui::Context) {
    context.set_fonts(definitions().clone());
}

#[cfg(test)]
mod tests;

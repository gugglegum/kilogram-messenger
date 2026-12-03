//! Actual egui font resolution, glyph atlas pixels and scalar-preserving layout.
//! No OS input/window, shaping or physical-network claim.
use super::*;
use anyhow::{Context, Result, ensure};
use egui::{Color32, FontId, RawInput};
use serde_json::json;
use std::{collections::BTreeMap, path::PathBuf, time::Instant};

const VISIBLE: &str = "АяAZé第二行中文漢字かなカナ한글🙂😀🦀🫶🫠❤👩💻\u{301}";
fn evidence() -> Result<PathBuf> {
    let path = PathBuf::from(
        std::env::var_os("KILOGRAM_DRAFT_TEST_EVIDENCE").context("Explicit Unicode evidence")?,
    )
    .canonicalize()?;
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp/usable-peer-chat")
        .canonicalize()?;
    ensure!(path.starts_with(base), "Own Unicode evidence only");
    Ok(path)
}
fn probe(bundled: bool, family: FontFamily, size: f32) -> Result<serde_json::Value> {
    let ctx = egui::Context::default();
    if bundled {
        install(&ctx);
    }
    let started = Instant::now();
    let mut image = None;
    let mut rows = Vec::new();
    let _ = ctx.run(RawInput::default(), |ctx| {
        ctx.fonts_mut(|fonts| {
            let font = FontId::new(size, family.clone());
            for c in VISIBLE.chars() {
                let known = fonts.has_glyph(&font, c);
                let galley = fonts.layout_no_wrap(c.to_string(), font.clone(), Color32::WHITE);
                let glyph = &galley.rows[0].glyphs[0];
                rows.push((
                    c,
                    known,
                    glyph.uv_rect,
                    galley.job.text.clone(),
                    glyph.advance_width,
                ));
            }
            image = Some(fonts.image());
        });
    });
    let first_ms = started.elapsed().as_secs_f64() * 1000.0;
    let image = image.context("Atlas")?;
    let mut result = Vec::new();
    for (c, known, uv, text, advance) in rows {
        ensure!(text == c.to_string(), "Font layout changed source scalar");
        let mut pixels = Vec::new();
        for y in usize::from(uv.min[1])..usize::from(uv.max[1]) {
            for x in usize::from(uv.min[0])..usize::from(uv.max[0]) {
                ensure!(x < image.size[0] && y < image.size[1], "Atlas bounds");
                pixels.push(image.pixels[y * image.size[0] + x].a());
            }
        }
        let ink = pixels.iter().filter(|&&alpha| alpha > 0).count();
        if bundled {
            ensure!(
                known && ink > 0,
                "Missing actual glyph/pixels U+{:04X}",
                c as u32
            );
        }
        result.push(json!({"scalar":c.to_string(),"codepoint":format!("U+{:04X}",c as u32),"has_glyph_not_replacement":known,
            "uv_min":uv.min,"uv_max":uv.max,"ink_pixels":ink,"alpha_blake3":blake3::hash(&pixels).to_hex().to_string(),"advance":advance}));
    }
    // The same layout in another frame reuses the same atlas/definitions.
    let mut repeated = None;
    let _ = ctx.run(RawInput::default(), |ctx| {
        ctx.fonts_mut(|f| {
            let _ = f.layout_no_wrap(
                VISIBLE.into(),
                FontId::new(size, family.clone()),
                Color32::WHITE,
            );
            repeated = Some(f.font_image_size());
        });
    });
    ensure!(
        repeated == Some(image.size),
        "Repeated glyphs grew the font atlas"
    );
    Ok(
        json!({"bundled":bundled,"family":format!("{family:?}"),"size":size,"first_fonts_layout_ms":first_ms,
        "atlas_size":image.size,"atlas_RGBA_bytes":image.pixels.len()*4,"repeat_atlas_stable":true,"glyphs":result}),
    )
}

#[test]
fn unicode_default_missing_glyphs_become_real_bundled_atlas_ink() -> Result<()> {
    let before = probe(false, FontFamily::Proportional, 16.0)?;
    for c in "第二行".chars() {
        let row = before["glyphs"]
            .as_array()
            .context("Baseline")?
            .iter()
            .find(|r| r["scalar"] == c.to_string())
            .context("Baseline scalar")?;
        ensure!(
            row["has_glyph_not_replacement"] == false,
            "Baseline unexpectedly contains CJK"
        );
    }
    let mut after = Vec::new();
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        for size in [13.0, 16.0, 24.0] {
            after.push(probe(true, family.clone(), size)?);
        }
    }
    let digest = |data: &[u8]| blake3::hash(data).to_hex().to_string();
    std::fs::write(
        evidence()?.join("glyph-coverage-atlas.json"),
        serde_json::to_vec_pretty(&json!({"passed":true,"actual_egui_raster_atlas":true,
        "before":before,"after":after,"embedded_bytes":CJK_BYTES.len()+EMOJI_BYTES.len(),
        "CJK_blake3":digest(CJK_BYTES),"emoji_blake3":digest(EMOJI_BYTES),"GPU":false,"OS_fonts_or_input":false}))?,
    )?;
    Ok(())
}

#[test]
fn unicode_layout_preserves_combining_variation_joiners_and_wrapping() -> Result<()> {
    let body = "Привет /accept\né e\u{301} 第二行 🙂 🫶 🫠\n❤\u{fe0e} ❤\u{fe0f} 👩\u{200d}💻";
    let ctx = egui::Context::default();
    install(&ctx);
    let mut proof = None;
    let _=ctx.run(RawInput::default(),|ctx| {
        ctx.fonts_mut(|fonts| {
            let id=FontId::proportional(16.0);
            let exact=fonts.layout_no_wrap(body.into(),id.clone(),Color32::WHITE);
            let mut glyphs=BTreeMap::new();
            for g in exact.rows.iter().flat_map(|r|&r.glyphs) {glyphs.insert(g.chr,json!({"advance":g.advance_width,"uv_min":g.uv_rect.min,"uv_max":g.uv_rect.max}));}
            let long=format!("{body}\n{}",body.replace('\n', " ").repeat(12));
            let wrapped=fonts.layout(long.clone(),id,Color32::WHITE,340.0);
            proof=Some((exact,wrapped,long,glyphs));
        });
    });
    let (exact, wrapped, long, glyphs) = proof.context("Layout")?;
    ensure!(
        exact.job.text == body && wrapped.job.text == long,
        "Font path mutated UTF-8 text"
    );
    let restored = exact
        .rows
        .iter()
        .map(|r| {
            let mut s = r.text();
            if r.ends_with_newline {
                s.push('\n');
            }
            s
        })
        .collect::<String>();
    ensure!(
        restored == body,
        "Layout dropped/normalized scalar sequence"
    );
    ensure!(
        wrapped.rows.len() > long.lines().count(),
        "Mixed text did not wrap"
    );
    ensure!(
        wrapped.rows.iter().all(|r| r.size.x <= 341.0),
        "Mixed text exceeded wrap width"
    );
    for c in ['\u{fe0e}', '\u{fe0f}', '\u{200d}'] {
        ensure!(
            glyphs[&c]["advance"] == 0.0,
            "Format character became a visible replacement/spacing glyph"
        );
        ensure!(
            glyphs[&c]["uv_min"] == glyphs[&c]["uv_max"],
            "Expected invisible selector/joiner has ink"
        );
    }
    ensure!(
        body.contains('é') && body.contains("e\u{301}"),
        "NFC/NFD case lost"
    );
    std::fs::write(
        evidence()?.join("unicode-layout.json"),
        serde_json::to_vec_pretty(&json!({"passed":true,"text":body,
        "utf8":body.as_bytes(),"original_scalars_preserved":true,"rows":exact.rows.len(),"wrapped_rows":wrapped.rows.len(),
        "zero_width_variation_joiners":true,"ZWJ_ligatures_supported":false,"glyphs":glyphs}))?,
    )?;
    Ok(())
}

#[test]
fn unicode_font_resources_are_static_shared_fallbacks() {
    let one = definitions();
    let two = definitions();
    assert!(std::ptr::eq(one, two));
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        let original = &FontDefinitions::default().families[&family];
        assert_eq!(
            &one.families[&family][..original.len()],
            original.as_slice()
        );
        assert_eq!(
            &one.families[&family][original.len()..],
            &[CJK.to_owned(), EMOJI.to_owned()]
        );
    }
    assert!(Arc::ptr_eq(&one.font_data[CJK], &two.font_data[CJK]));
    assert!(Arc::ptr_eq(&one.font_data[EMOJI], &two.font_data[EMOJI]));
}

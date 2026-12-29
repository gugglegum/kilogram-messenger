//! A contact's self-description is never a local alias or proof of identity.
//! Unnamed legacy and headless profiles use an entirely empty presentation.
use super::*;
use base64::engine::general_purpose::STANDARD;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Presentation {
    pub name: String,
    pub about: String,
    pub avatar: String,
}

impl Presentation {
    pub(crate) fn check(&self) -> Result<()> {
        if self.name.is_empty() {
            ensure!(
                self.about.is_empty() && self.avatar.is_empty(),
                "missing name"
            );
            return Ok(());
        }
        for (text, limit) in [(&self.name, 48), (&self.about, 160)] {
            ensure!(
                text.trim() == text
                    && text.chars().count() <= limit
                    && !text.chars().any(|c| c.is_control() || matches!(c,
                        '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
                        | '\u{2028}'..='\u{202e}' | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{feff}')),
                "invalid profile"
            );
        }
        if !self.avatar.is_empty() {
            // Only a thumbnail. The UI also limits pixel dimensions before decoding.
            ensure!(self.avatar.len() <= 4096, "oversize avatar");
            let bytes = STANDARD.decode(&self.avatar)?;
            ensure!(
                bytes.starts_with(&[0xff, 0xd8, 0xff]) && bytes.ends_with(&[0xff, 0xd9]),
                "invalid avatar"
            );
        }
        Ok(())
    }

    pub(crate) fn stored(bytes: Option<Vec<u8>>) -> Result<Self> {
        let value: Self = bytes
            .as_deref()
            .map(decode)
            .transpose()?
            .unwrap_or_default();
        value.check()?;
        Ok(value)
    }
}

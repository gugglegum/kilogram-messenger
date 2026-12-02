//! Preedit is volatile UI text, separate from a sendable draft. Only a commit
//! for the same displayed editor/navigation epoch becomes normal TextEdit input.
use zeroize::{Zeroize, Zeroizing};
#[derive(Default)]
pub(super) struct Composition {
    origin: Option<(String, u64)>,
    ambiguous: bool,
    pending: bool,
    pub preedit: Zeroizing<String>,
}
impl Composition {
    pub fn waiting(&self) -> bool {
        self.pending
    }
    pub fn clear(&mut self) {
        self.origin = None;
        self.ambiguous = false;
        self.pending = false;
        self.preedit.zeroize();
    }
    pub fn preedit(&mut self, text: &str, editor: Option<&str>, epoch: u64) {
        if text.is_empty() {
            self.preedit.zeroize();
            return;
        }
        if !self.pending {
            self.origin = editor.map(|key| (key.into(), epoch));
            self.ambiguous = editor.is_none();
            self.pending = true;
        } else if self
            .origin
            .as_ref()
            .is_none_or(|(key, old)| Some(key.as_str()) != editor || *old != epoch)
        {
            self.ambiguous = true;
        }
        self.preedit.zeroize();
        if text.len() <= 4096 {
            self.preedit.push_str(text)
        } else {
            self.ambiguous = true;
        }
    }
    pub fn matches(&self, editor: Option<&str>, epoch: u64) -> bool {
        !self.ambiguous
            && self.pending
            && self
                .origin
                .as_ref()
                .is_some_and(|(key, old)| Some(key.as_str()) == editor && *old == epoch)
    }
    pub fn commit(&mut self, editor: Option<&str>, epoch: u64) -> bool {
        let same = self.matches(editor, epoch);
        self.clear();
        same
    }
}

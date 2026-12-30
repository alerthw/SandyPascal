//! Share arithmetic across branches in the screen-probe ray activation shader.
//!
//! The placement is [`super::values`]' (conewaffler's, in larp:
//! https://github.com/conewaffler/larp/commit/0c35161fad8756bc0384b27d15c155ea23515e6f),
//! which looks for such programs on Radeon cards only. The caller selects the
//! compute shader by hash, whatever the card. This keeps the existing
//! optimizer mask and skips unrelated programs.

use super::*;

impl Module {
    /// Run after ordinary clean-up. Only live instructions still have valid
    /// function indices after unused declarations have been removed.
    pub(crate) fn reuse_screen_probe_values(&mut self, passes: u32) {
        if self.blocks.len() < 2 || passes & (REUSE | DEAD) != (REUSE | DEAD) {
            return;
        }
        let cfg = self.opt_config_for(passes, crate::emit::by_hash::current_opt_profile());
        if self.place_values(passes, cfg) {
            self.merge(passes & REUSE, cfg);
            self.drop_dead();
        }
    }
}

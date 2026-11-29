//! What the Copilot key hook does with each key event. Platform-neutral so the timing cases can be tested.
//!
//! The Copilot key arrives as Win down, Shift down, F23 down, F23 up, Shift up, Win up, often as one burst.
//! Windows opens Start when Win is released with nothing pressed in between that it saw, so once F23 is
//! taken away, the Win release has to be held back and sent again right after a harmless "mask" key.
//! Sending the mask key when F23 arrives is not enough: in a burst the real Win release is already queued
//! and lands first.

pub const VK_SHIFT: u32 = 0x10;
pub const VK_LSHIFT: u32 = 0xA0;
pub const VK_RSHIFT: u32 = 0xA1;
pub const VK_LWIN: u32 = 0x5B;
pub const VK_RWIN: u32 = 0x5C;
pub const VK_F23: u32 = 0x86;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Let the key through untouched.
    Pass,
    /// Drop the key.
    Swallow,
    /// Drop the key and open or hide LitePilot.
    Toggle,
    /// Drop this Win release, then send the mask key followed by the same Win release (vk given).
    ReleaseWin(u32),
}

#[derive(Default, Debug)]
pub struct CopilotKeys {
    win: bool,
    shift: bool,
    f23: bool,
    mask_win_up: bool,
}

impl CopilotKeys {
    pub const fn new() -> Self { CopilotKeys { win: false, shift: false, f23: false, mask_win_up: false } }

    /// One key event. `ours` marks keys LitePilot sent itself; `async_win`/`async_shift` are the system's view,
    /// used only as a second opinion for a Win or Shift pressed before the hook was in place.
    /// `handle`: true when the hook opens LitePilot itself (Windows owns the shortcut), false when a registered
    /// hotkey does that and the hook only keeps Start from opening.
    pub fn on_key(&mut self, vk: u32, up: bool, ours: bool, async_win: bool, async_shift: bool, handle: bool) -> Verdict {
        match vk {
            VK_LWIN | VK_RWIN => {
                if up {
                    self.win = false;
                    if !ours && std::mem::take(&mut self.mask_win_up) { return Verdict::ReleaseWin(vk); }
                } else if !self.win {
                    // A new press: forget an F23 release that never reached the hook.
                    self.win = true;
                    if !ours { self.f23 = false; self.mask_win_up = false; }
                }
                Verdict::Pass
            }
            VK_SHIFT | VK_LSHIFT | VK_RSHIFT => { self.shift = !up; Verdict::Pass }
            VK_F23 if !ours => {
                if up {
                    return if std::mem::take(&mut self.f23) && handle { Verdict::Swallow } else { Verdict::Pass };
                }
                if !((self.win || async_win) && (self.shift || async_shift)) { return Verdict::Pass; }
                self.mask_win_up = true;
                if !handle { return Verdict::Pass; }
                if std::mem::replace(&mut self.f23, true) { Verdict::Swallow } else { Verdict::Toggle } // held: key repeat
            }
            _ => Verdict::Pass,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Verdict::*;

    /// (vk, up) events through one state; returns the verdicts.
    fn run(k: &mut CopilotKeys, ev: &[(u32, bool)], handle: bool) -> Vec<Verdict> {
        ev.iter().map(|&(vk, up)| k.on_key(vk, up, false, false, false, handle)).collect()
    }
    const PRESS: [(u32, bool); 6] = [(VK_LWIN, false), (VK_LSHIFT, false), (VK_F23, false), (VK_F23, true), (VK_LSHIFT, true), (VK_LWIN, true)];

    #[test]
    fn copilot_press_toggles_once_and_holds_back_win_release() {
        let mut k = CopilotKeys::default();
        assert_eq!(run(&mut k, &PRESS, true), [Pass, Pass, Toggle, Swallow, Pass, ReleaseWin(VK_LWIN)]);
        // Our own re-sent Win release goes through and is not held back again.
        assert_eq!(k.on_key(VK_LWIN, true, true, false, false, true), Pass);
        // A second press works the same.
        assert_eq!(run(&mut k, &PRESS, true), [Pass, Pass, Toggle, Swallow, Pass, ReleaseWin(VK_LWIN)]);
    }

    #[test]
    fn works_when_the_system_key_state_lags_in_a_burst() {
        // The old hook asked GetAsyncKeyState, which can still say "up" for keys earlier in the same burst.
        let mut k = CopilotKeys::default();
        let v: Vec<_> = PRESS.iter().map(|&(vk, up)| k.on_key(vk, up, false, false, false, true)).collect();
        assert_eq!(v[2], Toggle);
        assert_eq!(v[5], ReleaseWin(VK_LWIN));
    }

    #[test]
    fn win_held_since_before_the_hook_uses_system_state() {
        let mut k = CopilotKeys::default();
        assert_eq!(k.on_key(VK_F23, false, false, true, true, true), Toggle);
        assert_eq!(k.on_key(VK_LWIN, true, false, false, false, true), ReleaseWin(VK_LWIN));
    }

    #[test]
    fn held_key_repeats_do_not_toggle_again() {
        let mut k = CopilotKeys::default();
        run(&mut k, &PRESS[..3], true);
        assert_eq!(run(&mut k, &[(VK_F23, false), (VK_F23, false)], true), [Swallow, Swallow]);
    }

    #[test]
    fn a_lost_f23_release_does_not_break_the_next_press() {
        // The old hook stayed "down" after a missed release: the next press did nothing and Start opened.
        let mut k = CopilotKeys::default();
        run(&mut k, &[(VK_LWIN, false), (VK_LSHIFT, false), (VK_F23, false)], true);
        run(&mut k, &[(VK_LSHIFT, true), (VK_LWIN, true)], true);
        k.on_key(VK_LWIN, true, true, false, false, true);
        assert_eq!(run(&mut k, &PRESS, true), [Pass, Pass, Toggle, Swallow, Pass, ReleaseWin(VK_LWIN)]);
    }

    #[test]
    fn guard_mode_passes_f23_to_the_registered_hotkey_but_still_masks_start() {
        let mut k = CopilotKeys::default();
        assert_eq!(run(&mut k, &PRESS, false), [Pass, Pass, Pass, Pass, Pass, ReleaseWin(VK_LWIN)]);
    }

    #[test]
    fn plain_win_and_other_win_shortcuts_are_untouched() {
        let mut k = CopilotKeys::default();
        assert_eq!(run(&mut k, &[(VK_LWIN, false), (VK_LWIN, true)], true), [Pass, Pass]);
        assert_eq!(run(&mut k, &[(VK_LWIN, false), (0x45, false), (0x45, true), (VK_LWIN, true)], true), [Pass; 4]);
        // F23 without Shift (another remapped key) is not the Copilot key.
        assert_eq!(run(&mut k, &[(VK_LWIN, false), (VK_F23, false), (VK_F23, true), (VK_LWIN, true)], true), [Pass; 4]);
        // Plain F23 is never taken.
        assert_eq!(run(&mut k, &[(VK_F23, false), (VK_F23, true)], true), [Pass, Pass]);
    }

    #[test]
    fn right_win_is_handled_too() {
        let mut k = CopilotKeys::default();
        let ev = [(VK_RWIN, false), (VK_RSHIFT, false), (VK_F23, false), (VK_F23, true), (VK_RSHIFT, true), (VK_RWIN, true)];
        assert_eq!(run(&mut k, &ev, true), [Pass, Pass, Toggle, Swallow, Pass, ReleaseWin(VK_RWIN)]);
    }
}

use llm_ime_fe_core::{
    CANDIDATE_REFRESH_WAIT, KeyAction, KeyDecision, KeyModifiers, VirtualKey,
    track_shift_combo, wait_for_candidate_refresh,
};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_MENU, VK_RCONTROL, VK_RMENU,
    VK_RSHIFT, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::TextServices::{ITfContext, ITfKeyEventSink_Impl};
use windows_core::{BOOL, GUID, InRef, Result};

use crate::com_try;
use crate::tsf::guids::GUID_IME_MODE_PRESERVED_KEY;
use crate::tsf::text_service::{PendingSelect, PreviewCacheEntry, TextService, TextService_Impl};

pub(crate) fn vk_to_virtual_key(vk: u32) -> VirtualKey {
    VirtualKey(vk as u16)
}

pub(crate) fn is_key_down(vk: u16) -> bool {
    (unsafe { GetKeyState(vk as i32) } as u16 & 0x8000) != 0
}

pub(crate) fn vk_to_char(vk: u32, shift: bool) -> Option<char> {
    if (b'A' as u32..=b'Z' as u32).contains(&vk) {
        let base = vk as u8;
        let ch = if shift { base } else { base + 32 };
        return Some(ch as char);
    }
    if (b'0' as u32..=b'9' as u32).contains(&vk) && !shift {
        return Some(vk as u8 as char);
    }
    None
}

pub(crate) fn current_modifiers_for_vk(vk: u32) -> KeyModifiers {
    let shift = is_key_down(VK_SHIFT.0) || is_key_down(VK_LSHIFT.0) || is_key_down(VK_RSHIFT.0);
    KeyModifiers {
        shift,
        control: is_key_down(VK_CONTROL.0)
            || is_key_down(VK_LCONTROL.0)
            || is_key_down(VK_RCONTROL.0),
        alt: is_key_down(VK_MENU.0) || is_key_down(VK_LMENU.0) || is_key_down(VK_RMENU.0),
        win: false,
        character: vk_to_char(vk, shift),
    }
}

pub(crate) fn current_modifiers() -> KeyModifiers {
    current_modifiers_for_vk(0)
}

fn is_shift_vk(vk: u32) -> bool {
    let v = vk as u16;
    v == VK_SHIFT.0 || v == VK_LSHIFT.0 || v == VK_RSHIFT.0
}

fn is_selection_trigger_key(vk: u32) -> bool {
    vk == VK_SPACE.0 as u32 || (b'1' as u32..=b'9' as u32).contains(&vk)
}

fn preview_or_cached(
    service: &TextService,
    vk: u32,
    lparam: isize,
    mods: &KeyModifiers,
) -> (KeyDecision, u64) {
    let (gen_id, cached) = {
        let gen_id = service
            .input
            .get()
            .map(|c| c.borrow().generation())
            .unwrap_or(0);
        let cached = service.ui.get().ok().and_then(|c| {
            let ui = c.borrow();
            match &ui.last_preview {
                Some(entry)
                    if entry.vk == vk && entry.lparam == lparam && entry.generation == gen_id =>
                {
                    Some(entry.decision.clone())
                }
                _ => None,
            }
        });
        (gen_id, cached)
    };

    if let Some(decision) = cached {
        return (decision, gen_id);
    }

    let decision = service
        .input
        .get()
        .map(|c| c.borrow().preview_key(vk_to_virtual_key(vk), mods))
        .unwrap_or_default();

    if let Ok(ui_cell) = service.ui.get() {
        ui_cell.borrow_mut().last_preview = Some(PreviewCacheEntry {
            vk,
            lparam,
            generation: gen_id,
            decision: decision.clone(),
        });
    }

    (decision, gen_id)
}

impl ITfKeyEventSink_Impl for TextService_Impl {
    fn OnSetFocus(&self, _fforeground: BOOL) -> Result<()> {
        Ok(())
    }

    fn OnTestKeyDown(
        &self,
        _pic: InRef<'_, ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Result<BOOL> {
        com_try!({
            if self.keyboard_disabled.get()?.get() {
                return Ok(false.into());
            }
            let vk = wparam.0 as u32;
            if is_shift_vk(vk) {
                return Ok(false.into());
            }
            let mods = current_modifiers_for_vk(vk);
            let (decision, _) = preview_or_cached(self, vk, lparam.0, &mods);
            Ok(decision.eaten().into())
        })
    }

    fn OnTestKeyUp(
        &self,
        _pic: InRef<'_, ITfContext>,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Result<BOOL> {
        Ok(false.into())
    }

    fn OnKeyDown(
        &self,
        pic: InRef<'_, ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Result<BOOL> {
        com_try!({
            if self.keyboard_disabled.get()?.get() {
                return Ok(false.into());
            }
            let vk = wparam.0 as u32;
            let mods = current_modifiers_for_vk(vk);

            // Track pure Shift vs Shift+<key> combos.
            let prev_combo = self.shift_combo_used.get()?.get();
            let other_mod = mods.control || mods.alt || mods.win;
            let next_combo = track_shift_combo(
                vk_to_virtual_key(vk),
                mods.shift,
                other_mod,
                prev_combo,
            );
            self.shift_combo_used.get()?.set(next_combo);

            if is_shift_vk(vk) {
                return Ok(false.into());
            }

            let Some(ctx) = pic.as_ref() else {
                return Ok(false.into());
            };
            let cid = self.client_id.get()?.get();

            // Loading-state 400ms wait + pending_select deferral for selection trigger keys.
            let (is_loading, is_offline, is_composing) = {
                let input = self.input.get()?.borrow();
                (input.loading(), input.offline(), input.composing())
            };

            if is_loading && !is_offline && is_composing && is_selection_trigger_key(vk) {
                let worker_opt = self.worker.get()?.borrow().as_ref().is_some();
                if worker_opt {
                    let mut input_local = self.input.get()?.borrow().clone();
                    let worker_cell = self.worker.get()?;
                    let _ready = wait_for_candidate_refresh(
                        &mut input_local,
                        |inp| {
                            let events = worker_cell
                                .borrow()
                                .as_ref()
                                .map(|w| w.drain_events())
                                .unwrap_or_default();
                            for ev in events {
                                TextService::apply_event_to_input(inp, &ev);
                            }
                        },
                        || {
                            worker_cell
                                .borrow()
                                .as_ref()
                                .map(|w| w.snapshot_seq())
                                .unwrap_or(0)
                        },
                        |seen, timeout| {
                            worker_cell
                                .borrow()
                                .as_ref()
                                .map(|w| w.wait_since(seen, timeout) != seen)
                                .unwrap_or(false)
                        },
                        CANDIDATE_REFRESH_WAIT,
                    );
                    *self.input.get()?.borrow_mut() = input_local;
                }

                let still_loading = {
                    let input = self.input.get()?.borrow();
                    input.loading() && !input.offline() && !input.has_fresh_candidates()
                };
                if still_loading {
                    let gen_id = self.current_generation();
                    self.ui.get()?.borrow_mut().pending_select = Some(PendingSelect {
                        generation: gen_id,
                        vk,
                        lparam: lparam.0,
                    });
                    return Ok(true.into());
                }
            }

            let (decision, _) = preview_or_cached(self, vk, lparam.0, &mods);
            if decision.action == KeyAction::Pass {
                return Ok(false.into());
            }

            let eaten = self.execute_decision(ctx, cid, &decision)?;
            Ok(eaten.into())
        })
    }

    fn OnKeyUp(
        &self,
        _pic: InRef<'_, ITfContext>,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Result<BOOL> {
        com_try!({
            if self.keyboard_disabled.get()?.get() {
                return Ok(false.into());
            }
            let vk = wparam.0 as u32;
            if is_shift_vk(vk) {
                let combo_used = self.shift_combo_used.get()?.replace(false);
                if !combo_used {
                    self.toggle_ascii_mode();
                }
            }
            Ok(false.into())
        })
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn OnPreservedKey(&self, _pic: InRef<'_, ITfContext>, rguid: *const GUID) -> Result<BOOL> {
        com_try!({
            if rguid.is_null() {
                return Ok(false.into());
            }
            if unsafe { *rguid } == GUID_IME_MODE_PRESERVED_KEY {
                self.toggle_ascii_mode();
                return Ok(true.into());
            }
            Ok(false.into())
        })
    }
}

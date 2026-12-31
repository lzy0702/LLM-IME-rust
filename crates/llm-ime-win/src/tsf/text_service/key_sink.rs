use llm_ime_fe_core::{
    BackendUiState, CANDIDATE_REFRESH_WAIT, KeyAction, KeyDecision, KeyModifiers, VirtualKey,
    track_shift_combo, wait_for_candidate_refresh,
};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardState, ToUnicode, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
    VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::TextServices::{
    GUID_COMPARTMENT_EMPTYCONTEXT, GUID_COMPARTMENT_KEYBOARD_DISABLED,
    GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, ITfCompartmentMgr, ITfContext, ITfKeyEventSink_Impl,
};
use windows_core::{BOOL, GUID, InRef, Interface, Result};

use crate::com_try;
use crate::tsf::guids::GUID_IME_MODE_PRESERVED_KEY;
use crate::tsf::text_service::{
    PendingSelect, PreviewCacheEntry, TextService, TextService_Impl, compartments,
};

pub(crate) fn vk_to_virtual_key(vk: u32) -> VirtualKey {
    VirtualKey(vk as u16)
}

pub(crate) fn is_key_down(vk: u16) -> bool {
    (unsafe { GetKeyState(vk as i32) } as u16 & 0x8000) != 0
}

fn fallback_vk_to_char(vk: u32, shift: bool) -> Option<char> {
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

pub(crate) fn translate_vk_to_char(vk: u32, lparam: isize, shift: bool) -> Option<char> {
    let mut keyboard_state = [0u8; 256];
    let mut text = [0u16; 4];
    if unsafe { GetKeyboardState(&mut keyboard_state) }.is_ok() {
        // Ensure shift bit in `keyboard_state` matches live `shift` check even in synthetic tests.
        if shift {
            keyboard_state[VK_SHIFT.0 as usize] |= 0x80;
        }
        let scan_code = ((lparam as usize) >> 16) as u32 & 0xff;
        let count = unsafe { ToUnicode(vk, scan_code, Some(&keyboard_state), &mut text, 0) };
        if count > 0 {
            if let Some(ch) = char::from_u32(u32::from(text[0])) {
                return Some(ch);
            }
        }
    }
    fallback_vk_to_char(vk, shift)
}

pub(crate) fn current_modifiers_for_vk(vk: u32, lparam: isize) -> KeyModifiers {
    let shift = is_key_down(VK_SHIFT.0) || is_key_down(VK_LSHIFT.0) || is_key_down(VK_RSHIFT.0);
    let control =
        is_key_down(VK_CONTROL.0) || is_key_down(VK_LCONTROL.0) || is_key_down(VK_RCONTROL.0);
    let alt = is_key_down(VK_MENU.0) || is_key_down(VK_LMENU.0) || is_key_down(VK_RMENU.0);
    let win = is_key_down(VK_LWIN.0) || is_key_down(VK_RWIN.0);
    let character = if control || alt || win {
        None
    } else {
        translate_vk_to_char(vk, lparam, shift)
    };
    KeyModifiers {
        shift,
        control,
        alt,
        win,
        character,
    }
}

fn is_shift_vk(vk: u32) -> bool {
    let v = vk as u16;
    v == VK_SHIFT.0 || v == VK_LSHIFT.0 || v == VK_RSHIFT.0
}

fn is_selection_trigger_key(vk: u32) -> bool {
    vk == VK_SPACE.0 as u32 || (b'1' as u32..=b'9' as u32).contains(&vk)
}

fn is_context_keyboard_disabled(service: &TextService, ctx: Option<&ITfContext>) -> bool {
    if service
        .keyboard_disabled
        .get()
        .map(|c| c.get())
        .unwrap_or(false)
    {
        return true;
    }
    if !service
        .input
        .get()
        .map(|c| c.borrow().enabled())
        .unwrap_or(true)
    {
        return true;
    }
    if let Some(tm) = service
        .tsf
        .get()
        .ok()
        .and_then(|c| c.borrow().thread_mgr.clone())
    {
        if let Ok(mgr) = tm.cast::<ITfCompartmentMgr>() {
            if compartments::read_compartment_i4(&mgr, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)
                == Some(0)
            {
                return true;
            }
            if compartments::read_compartment_i4(&mgr, &GUID_COMPARTMENT_KEYBOARD_DISABLED)
                .unwrap_or(0)
                != 0
            {
                return true;
            }
        }
    }
    if let Some(context) = ctx {
        if let Ok(cmgr) = context.cast::<ITfCompartmentMgr>() {
            if compartments::read_compartment_i4(&cmgr, &GUID_COMPARTMENT_KEYBOARD_DISABLED)
                .unwrap_or(0)
                != 0
            {
                return true;
            }
            if compartments::read_compartment_i4(&cmgr, &GUID_COMPARTMENT_EMPTYCONTEXT)
                .unwrap_or(0)
                != 0
            {
                return true;
            }
        }
    }
    false
}

fn update_shift_combo_tracker(service: &TextService, vk: u32, mods: &KeyModifiers) -> Result<()> {
    let prev_combo = service.shift_combo_used.get()?.get();
    let other_mod = mods.control || mods.alt || mods.win;
    let next_combo = track_shift_combo(vk_to_virtual_key(vk), mods.shift, other_mod, prev_combo);
    service.shift_combo_used.get()?.set(next_combo);
    Ok(())
}

fn invalidate_last_preview(service: &TextService) {
    if let Ok(ui_cell) = service.ui.get() {
        ui_cell.borrow_mut().last_preview = None;
    }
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
    fn OnSetFocus(&self, fforeground: BOOL) -> Result<()> {
        com_try!({
            if !fforeground.as_bool() {
                self.cancel_input();
            }
            Ok(())
        })
    }

    fn OnTestKeyDown(
        &self,
        pic: InRef<'_, ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Result<BOOL> {
        com_try!({
            let vk = wparam.0 as u32;
            let mods = current_modifiers_for_vk(vk, lparam.0);
            update_shift_combo_tracker(self, vk, &mods)?;

            if is_context_keyboard_disabled(self, pic.as_ref()) {
                invalidate_last_preview(self);
                return Ok(false.into());
            }
            if is_shift_vk(vk) {
                return Ok(false.into());
            }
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
        com_try!({
            invalidate_last_preview(self);
            Ok(false.into())
        })
    }

    fn OnKeyDown(
        &self,
        pic: InRef<'_, ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Result<BOOL> {
        com_try!({
            let vk = wparam.0 as u32;
            let mods = current_modifiers_for_vk(vk, lparam.0);
            update_shift_combo_tracker(self, vk, &mods)?;

            if is_context_keyboard_disabled(self, pic.as_ref()) {
                invalidate_last_preview(self);
                let has_comp = self
                    .composition
                    .get()
                    .map(|c| c.borrow().has_composition())
                    .unwrap_or(false);
                let composing = self
                    .input
                    .get()
                    .map(|c| c.borrow().composing())
                    .unwrap_or(false);
                if has_comp || composing {
                    self.cancel_input();
                }
                return Ok(false.into());
            }

            if is_shift_vk(vk) {
                return Ok(false.into());
            }

            let Some(ctx) = pic.as_ref() else {
                return Ok(false.into());
            };
            let cid = self.client_id.get()?.get();

            let (mut decision, before_gen) = preview_or_cached(self, vk, lparam.0, &mods);
            invalidate_last_preview(self);

            // Loading-state 400ms wait + pending_select deferral for Space/1..9 CommitRaw and CommitPunctuation.
            let waitable_commit = (is_selection_trigger_key(vk)
                && !mods.shift
                && decision.action == KeyAction::CommitRaw)
                || decision.action == KeyAction::CommitPunctuation;

            let (is_loading, is_offline, is_composing) = {
                let input = self.input.get()?.borrow();
                (input.loading(), input.offline(), input.composing())
            };

            if waitable_commit && is_loading && !is_offline && is_composing {
                let worker_taken = self
                    .worker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                let mut refreshed = false;
                let mut saw_online = false;
                let mut saw_offline = false;
                if let Some(worker) = worker_taken {
                    let mut input_local = self.input.get()?.borrow().clone();
                    let mut latest_settings: Option<llm_ime_fe_core::FrontendSettings> = None;
                    refreshed = wait_for_candidate_refresh(
                        &mut input_local,
                        |inp| {
                            let events = worker.drain_events();
                            for ev in events {
                                match &ev {
                                    crate::ipc::WorkerEvent::SettingsUpdated(s) => {
                                        latest_settings = Some(s.clone());
                                        saw_online = true;
                                    }
                                    crate::ipc::WorkerEvent::CandidatesReady { .. }
                                    | crate::ipc::WorkerEvent::SessionReady
                                    | crate::ipc::WorkerEvent::Committed => {
                                        saw_online = true;
                                    }
                                    crate::ipc::WorkerEvent::Offline { .. } => {
                                        saw_offline = true;
                                    }
                                }
                                TextService::apply_event_to_input(inp, &ev);
                            }
                        },
                        || worker.snapshot_seq(),
                        |seen, timeout| worker.wait_since(seen, timeout) != seen,
                        CANDIDATE_REFRESH_WAIT,
                    );
                    *self.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);
                    *self.input.get()?.borrow_mut() = input_local;

                    let mut notify_lb = false;
                    if let Ok(ui_cell) = self.ui.get() {
                        let mut ui = ui_cell.borrow_mut();
                        if let Some(s) = latest_settings {
                            ui.langbar_state.punct_style = s.punct_style;
                            ui.langbar_state.charset = s.charset;
                            ui.settings = s;
                            notify_lb = true;
                        }
                        if saw_offline && !saw_online {
                            if ui.langbar_state.backend != BackendUiState::Offline {
                                ui.langbar_state.backend = BackendUiState::Offline;
                                notify_lb = true;
                            }
                        } else if saw_online
                            && ui.langbar_state.backend != BackendUiState::Online
                        {
                            ui.langbar_state.backend = BackendUiState::Online;
                            notify_lb = true;
                        }
                    }
                    if notify_lb {
                        self.notify_langbar_sink();
                    }
                }

                let (after_gen, after_composing, still_loading, after_offline, has_fresh) = {
                    let input = self.input.get()?.borrow();
                    (
                        input.generation(),
                        input.composing(),
                        input.loading(),
                        input.offline(),
                        input.has_fresh_candidates(),
                    )
                };

                let advanced = refreshed || after_gen != before_gen || !after_composing;
                if advanced {
                    invalidate_last_preview(self);
                    decision = self
                        .input
                        .get()?
                        .borrow()
                        .preview_key(vk_to_virtual_key(vk), &mods);
                }

                if still_loading && !after_offline && !has_fresh {
                    self.ui.get()?.borrow_mut().pending_select = Some(PendingSelect {
                        generation: after_gen,
                        vk,
                        lparam: lparam.0,
                        modifiers: mods,
                    });
                    return Ok(true.into());
                }
            }

            if !decision.eaten() {
                return Ok(false.into());
            }

            let eaten = self.execute_decision(ctx, cid, &decision)?;
            Ok(eaten.into())
        })
    }

    fn OnKeyUp(
        &self,
        _pic: InRef<'_, ITfContext>,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Result<BOOL> {
        com_try!({
            invalidate_last_preview(self);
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
                if self.shift_combo_used.get()?.replace(false) {
                    return Ok(false.into());
                }
                self.toggle_ascii_mode();
                return Ok(true.into());
            }
            Ok(false.into())
        })
    }
}
